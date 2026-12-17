//! One build of `origin/main` per repo, kept by the app in its own folder, as
//! the default source for seeding new worker folders (see `seed.rs`).
//!
//! Layout, under `<data folder>/seeds/<repo id>/`:
//! - `current/`: a detached git worktree of main with its build folders. Done.
//! - `next/`: the build in progress. Only ever swapped in after a good build.
//! - `finished.json`: the marker, written after a good build and the swap. A
//!   seed with no marker is not finished and is never used.
//! - `attempt.json`: when the last build started and whether it worked.
//!
//! Rules:
//! - Off until the user allowed it for the repo, after the consent box showed
//!   the command, the folder and the expected disk (`consent`).
//! - Git calls go through `safe_git` (no repo hooks, no repo config that
//!   steers git). The build gets the same environment rules as an agent's
//!   start: no app token, the same compiler cache choice.
//! - Never in the way of a worker: a background thread, low priority, one
//!   build at a time in the whole app, not on battery, not when the disk
//!   would be left under the margin. A failed build keeps the old seed, logs
//!   one line, and is not tried again for an hour.
//! - The seed folder is never a worker folder, never inside one, never holds
//!   one (checked with links, `..` and letter case resolved, `check_folder`).

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::words::disk_space;

/// Main must have moved by more than this many commits to rebuild.
pub const MIN_COMMITS: u64 = 20;
/// The shortest time between two builds of one repo.
pub const MIN_GAP: u64 = 3600;
/// The most one seed may hold.
pub const CAP: u64 = 30 << 30;
/// The longest a swap waits for the copies that read the seed.
const SWAP_WAIT: Duration = Duration::from_secs(600);
/// The longest one build may run.
pub const BUILD_LIMIT: Duration = Duration::from_secs(3 * 3600);

/// The ref the seed is built from.
const MAIN: &str = "origin/main";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Marker {
    pub commit: String,
    /// SHA-256 of `Cargo.lock` at `commit`; empty when there is none.
    pub lock: String,
    /// Seconds since 1970 when the build ended.
    pub finished: u64,
    pub bytes: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Attempt {
    pub at: u64,
    pub ok: bool,
}

/// `<data folder>/seeds`, in the folder the app really uses.
pub fn root() -> Option<PathBuf> {
    crate::store::folder().map(|folder| folder.join("seeds"))
}

/// A stable folder name for a repo: its name and a hash of its path.
pub fn repo_id(repo: &Path) -> String {
    // Only the text of the path: this runs on the window thread too, and
    // must never touch the disk.
    let hash = Sha256::digest(repo.to_string_lossy().to_lowercase().as_bytes());
    let name: String = repo
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(24)
        .collect();
    let short = hex(&hash[..6]);
    format!("{name}-{short}")
}

pub fn seed_folder(root: &Path, repo: &Path) -> PathBuf {
    root.join(repo_id(repo))
}

/// The commands that build the repo, found from its files.
pub fn commands(repo: &Path) -> Vec<Vec<String>> {
    if repo.join("Cargo.toml").is_file() {
        return vec![
            vec!["cargo".into(), "build".into()],
            vec!["cargo".into(), "test".into(), "--no-run".into()],
        ];
    }
    Vec::new()
}

pub fn command_text(commands: &[Vec<String>]) -> String {
    commands
        .iter()
        .map(|c| c.join(" "))
        .collect::<Vec<_>>()
        .join(" && ")
}

/// What the consent box shows, before anything runs.
#[derive(Debug, PartialEq)]
pub struct Consent {
    pub command: String,
    /// Where it runs: the seed's own folder.
    pub folder: PathBuf,
    pub disk: String,
}

impl Consent {
    pub fn text(&self) -> String {
        format!(
            "Sugento will run `{}` in {}, a separate copy of origin/main kept by the app. \
             Expected disk: {}. It runs in the background at low priority, one at a time, \
             never on battery, and never leaves the disk with under {} free. \
             Git hooks of the repo are not run. Turning it off deletes the copy.",
            self.command,
            self.folder.join("current").display(),
            self.disk,
            disk_space(crate::seed::MARGIN),
        )
    }
}

/// `None` when no build command is known for the repo: nothing to allow.
pub fn consent(repo: &Path, root: &Path) -> Option<Consent> {
    consent_with_clock(repo, root, std::time::Instant::now)
}

fn consent_with_clock(
    repo: &Path,
    root: &Path,
    mut now: impl FnMut() -> std::time::Instant,
) -> Option<Consent> {
    let commands = commands(repo);
    if commands.is_empty() {
        return None;
    }
    let deadline = now() + LOOK;
    let (known, whole) = folder_bytes_until(&repo.join("target"), || now() >= deadline);
    let disk = if known > 0 {
        format!(
            "{} {} (the size of this repo's target folder now{})",
            if whole { "about" } else { "at least" },
            disk_space(known),
            if whole { "" } else { ", a quick look" }
        )
    } else {
        "unknown until the first build; a Rust build is often 1 to 10 GB".to_owned()
    };
    Some(Consent {
        command: command_text(&commands),
        folder: seed_folder(root, repo),
        disk,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Total size below `dir`, skipping links. The flag says whether the walk
/// finished before `stop` asked it to return.
fn folder_bytes_until(dir: &Path, mut stop: impl FnMut() -> bool) -> (u64, bool) {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            if stop() {
                return (total, false);
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() && !is_link(&meta) {
                stack.push(entry.path());
            } else if meta.is_file() {
                total += meta.len();
            }
        }
    }
    (total, true)
}

/// The most time the consent box spends looking at the disk (it runs when
/// the user clicks, on the UI thread).
const LOOK: Duration = Duration::from_millis(50);

fn is_link(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

// ---- the refresh rule -------------------------------------------------

/// Why a build is due.
#[derive(Debug, PartialEq)]
pub enum Why {
    First,
    Moved(u64),
    Lockfile,
}

/// Decides whether to build now. `behind` is how many commits main is ahead
/// of the seed's commit; `lock` is the hash of main's lockfile.
pub fn due(
    marker: Option<&Marker>,
    last: Option<&Attempt>,
    now: u64,
    behind: u64,
    lock: &str,
) -> Option<Why> {
    if last.is_some_and(|a| now.saturating_sub(a.at) < MIN_GAP) {
        return None;
    }
    let Some(marker) = marker else {
        return Some(Why::First);
    };
    if marker.lock != lock {
        return Some(Why::Lockfile);
    }
    (behind > MIN_COMMITS).then_some(Why::Moved(behind))
}

// ---- the files --------------------------------------------------------

fn read_json<T: for<'a> Deserialize<'a>>(path: &Path) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string(value)?)?;
    std::fs::rename(&tmp, path)
}

pub fn marker(folder: &Path) -> Option<Marker> {
    read_json(&folder.join("finished.json"))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The folder to seed from: only when the marker says it is finished, the
/// folder is a plain folder, and it is safe (`check_folder`).
pub fn finished_source(repo: &Path, root: &Path, workers: &[PathBuf]) -> Option<(PathBuf, Marker)> {
    let folder = seed_folder(root, repo);
    check_folder(repo, &folder, workers).ok()?;
    let marker = marker(&folder).filter(|m| !m.commit.is_empty())?;
    let current = folder.join("current");
    let meta = std::fs::symlink_metadata(&current).ok()?;
    (meta.is_dir() && !is_link(&meta)).then_some((current, marker))
}

/// True when `path` is the app's seed area or inside it.
pub fn in_seed_area(path: &Path) -> bool {
    root().is_some_and(|root| overlaps(&fold(path), &fold(&root)))
}

// ---- worker folders never the seed -------------------------------------

/// `path` with links resolved as far as it exists, `..` resolved by hand for
/// the rest, and letters lowered, so two spellings of one place compare equal
/// (also on a case-sensitive disk: that is only ever stricter).
pub fn fold(path: &Path) -> PathBuf {
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut base = path.to_path_buf();
    let found = loop {
        if let Ok(real) = base.canonicalize() {
            break real;
        }
        match (base.file_name().map(|n| n.to_os_string()), base.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name);
                base = parent.to_path_buf();
            }
            _ => {
                // `..` at the end has no file name: keep it for the lexical pass.
                break path.to_path_buf();
            }
        }
    };
    let mut out = found;
    for part in tail.into_iter().rev() {
        if part == ".." {
            out.pop();
        } else if part != "." {
            out.push(part);
        }
    }
    // A lexical pass for anything left (a path that does not exist at all).
    let mut clean = PathBuf::new();
    for part in out.components() {
        match part {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => {}
            other => clean.push(other.as_os_str().to_string_lossy().to_lowercase()),
        }
    }
    clean
}

/// One is the other, or inside it.
fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Refuses a seed folder that is, holds or sits inside the repo, the
/// worktrees folder, a worker folder git lists, or a worker folder the app
/// knows. Meant for the destination of a build and the source of a seed.
pub fn check_folder(repo: &Path, seed: &Path, workers: &[PathBuf]) -> Result<(), String> {
    let mine = fold(seed);
    let mut others: Vec<(String, PathBuf)> = vec![("the repo".to_owned(), repo.to_path_buf())];
    if let Some(parent) = repo.parent() {
        others.push((
            "the worktrees folder".to_owned(),
            parent.join(".sugento-worktrees"),
        ));
    }
    for listed in crate::seed::listed_worktrees(repo) {
        // The seed's own worktrees are listed too: they are not workers.
        if !fold(&listed).starts_with(&mine) {
            others.push(("a worker folder".to_owned(), listed));
        }
    }
    for worker in workers {
        others.push(("a worker folder".to_owned(), worker.clone()));
    }
    for (what, other) in others {
        if overlaps(&mine, &fold(&other)) {
            return Err(format!(
                "the seed folder is, or is inside or around, {what}"
            ));
        }
    }
    Ok(())
}

// ---- the machine -------------------------------------------------------

/// What the machine looks like, so tests can change it.
pub struct Machine {
    pub free_bytes: fn(&Path) -> Option<u64>,
    pub margin: u64,
    pub on_battery: fn() -> bool,
    pub now: fn() -> u64,
    /// Is the repo's app seed allowed right now? Asked again right before the
    /// swap, never taken from a copy made at the start.
    pub allowed: fn(&Path) -> bool,
}

impl Machine {
    pub fn real() -> Self {
        Machine {
            free_bytes: crate::seed::free_bytes,
            margin: crate::seed::MARGIN,
            on_battery,
            now: now_secs,
            allowed,
        }
    }
}

/// The repos whose app seed is allowed now, by id. The app keeps it equal to
/// its saved settings (`sync_allowed`, and on every switch); background
/// threads read it, so they never act on a stale copy.
static ALLOWED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn allowed_list() -> std::sync::MutexGuard<'static, Vec<String>> {
    ALLOWED.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn set_allowed(repo: &Path, on: bool) {
    let id = repo_id(repo);
    let mut list = allowed_list();
    list.retain(|i| *i != id);
    if on {
        list.push(id);
    }
}

/// Makes the list exactly these repos.
pub fn sync_allowed<'a>(repos: impl Iterator<Item = &'a Path>) {
    *allowed_list() = repos.map(repo_id).collect();
}

pub fn allowed(repo: &Path) -> bool {
    let id = repo_id(repo);
    allowed_list().contains(&id)
}

/// True when the computer runs on its battery. Unknown counts as plugged in.
pub fn on_battery() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
        // SAFETY: the pointer is valid for the call.
        let ok = unsafe { GetSystemPowerStatus(&mut status) };
        // ACLineStatus: 0 = offline (on battery), 1 = online, 255 = unknown.
        ok != 0 && status.ACLineStatus == 0
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(dir) = std::fs::read_dir("/sys/class/power_supply") else {
            return false;
        };
        dir.flatten().any(|entry| {
            std::fs::read_to_string(entry.path().join("status"))
                .is_ok_and(|s| s.trim() == "Discharging")
        })
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

// ---- the build ---------------------------------------------------------

/// How one try ended. `Skipped` and `Failed` hold the one line to log.
#[derive(Debug, PartialEq)]
pub enum Report {
    NotDue,
    Skipped(String),
    Failed(String),
    Built(String),
}

/// Runs the build commands in a folder. The real one is `run_build`; tests
/// pass their own.
pub type Build<'a> = &'a dyn Fn(&Path, &[Vec<String>], &AtomicBool) -> Result<(), String>;

static BUSY: AtomicBool = AtomicBool::new(false);

struct OneAtATime;

impl OneAtATime {
    fn take() -> Option<Self> {
        BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| OneAtATime)
    }
}

impl Drop for OneAtATime {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

fn git(folder: &Path, args: &[&str]) -> Result<String, String> {
    let out = crate::safe_git::command(folder)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// Deletes `folder/name` (`current`, `next` or `old`). Every check comes
/// before any git call or delete: the name is one of those, the path is a
/// plain folder (a link is only unlinked, never followed), and its canonical
/// path is directly inside the seed folder with that same name. Only then git
/// forgets it (by its canonical path) and it is deleted; the canonical path is
/// printed before the recursive delete.
fn remove_part(repo: &Path, folder: &Path, name: &str) {
    let path = folder.join(name);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        let _ = git(repo, &["worktree", "prune"]);
        return;
    };
    if !matches!(name, "current" | "next" | "old") {
        return;
    }
    if is_link(&meta) {
        // Only the link itself goes; what it points to is never touched.
        eprintln!("sugento: managed seed: unlinking {}", path.display());
        if std::fs::remove_dir(&path).is_err() {
            let _ = std::fs::remove_file(&path);
        }
        let _ = git(repo, &["worktree", "prune"]);
        return;
    }
    let (Ok(real), Ok(real_parent)) = (path.canonicalize(), folder.canonicalize()) else {
        return;
    };
    let named = real.file_name().is_some_and(|n| n == name);
    if !meta.is_dir() || real.parent() != Some(real_parent.as_path()) || !named {
        eprintln!(
            "sugento: managed seed: not deleting {}, not a plain folder of the seed",
            path.display()
        );
        return;
    }
    let _ = git(
        repo,
        &["worktree", "remove", "--force", &real.to_string_lossy()],
    );
    if real.exists() {
        eprintln!("sugento: managed seed: deleting {}", real.display());
        let _ = std::fs::remove_dir_all(&real);
    }
    let _ = git(repo, &["worktree", "prune"]);
}

/// Builds that run now, by repo id, each with its stop flag.
type Running = Vec<(String, std::sync::Arc<AtomicBool>)>;

static RUNNING: std::sync::Mutex<Running> = std::sync::Mutex::new(Vec::new());

fn running() -> std::sync::MutexGuard<'static, Running> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The user turned the repo's app seed off: a build that runs is stopped, and
/// can no longer put its result in place.
/// Returns the builds it stopped: the delete that follows (`delete_after`)
/// belongs to exactly these.
pub fn switch_off(repo: &Path) -> Vec<std::sync::Arc<AtomicBool>> {
    let id = repo_id(repo);
    let mut stopped = Vec::new();
    for (_, flag) in running().iter().filter(|(i, _)| *i == id) {
        flag.store(true, Ordering::Relaxed);
        stopped.push(flag.clone());
    }
    stopped
}

/// One try: builds when due, swaps the result in. Never blocks anything but
/// its own thread. `repo` is the main checkout.
pub fn refresh(
    repo: &Path,
    root: &Path,
    workers: &[PathBuf],
    machine: &Machine,
    build: Build,
    cancel: &AtomicBool,
) -> Report {
    let commands = commands(repo);
    if commands.is_empty() {
        return Report::NotDue;
    }
    if !(machine.allowed)(repo) {
        return Report::Skipped("managed seed: skipped, it is switched off".into());
    }
    let folder = seed_folder(root, repo);
    if let Err(why) = check_folder(repo, &folder, workers) {
        return Report::Skipped(format!("managed seed: skipped, {why}"));
    }
    let Some(_turn) = OneAtATime::take() else {
        return Report::Skipped("managed seed: skipped, another seed build is running".into());
    };
    if (machine.on_battery)() {
        return Report::Skipped("managed seed: skipped, the computer is on battery".into());
    }
    let Ok(head) = git(
        repo,
        &["rev-parse", "--verify", &format!("{MAIN}^{{commit}}")],
    ) else {
        return Report::Skipped(format!("managed seed: skipped, no {MAIN} in the repo"));
    };
    let lock = git(repo, &["show", &format!("{head}:Cargo.lock")])
        .map(|text| hex(&Sha256::digest(text.as_bytes())))
        .unwrap_or_default();
    let old = marker(&folder);
    let old_marker = old.clone();
    let behind = old
        .as_ref()
        .and_then(|m| {
            git(
                repo,
                &["rev-list", "--count", &format!("{}..{head}", m.commit)],
            )
            .ok()
        })
        .and_then(|n| n.parse().ok())
        // A commit that is gone counts as far behind.
        .unwrap_or(if old.is_some() { u64::MAX } else { 0 });
    let last: Option<Attempt> = read_json(&folder.join("attempt.json"));
    let now = (machine.now)();
    if due(old.as_ref(), last.as_ref(), now, behind, &lock).is_none() {
        return Report::NotDue;
    }
    let expected = old.as_ref().map_or(0, |m| m.bytes);
    if std::fs::create_dir_all(&folder).is_err() {
        return Report::Skipped("managed seed: skipped, cannot make its folder".into());
    }
    match (machine.free_bytes)(&folder) {
        Some(free) if free >= expected.saturating_add(machine.margin) => {}
        Some(_) => return Report::Skipped("managed seed: skipped, the disk is too full".into()),
        None => return Report::Skipped("managed seed: skipped, free disk is not known".into()),
    }
    // Written first: a crash or a failure waits for the gap, no retry loop.
    let _ = write_json(
        &folder.join("attempt.json"),
        &Attempt { at: now, ok: false },
    );

    let fail = |why: String| {
        remove_part(repo, &folder, "next");
        Report::Failed(format!("managed seed: build failed, old seed kept: {why}"))
    };
    // The setting is asked before every git step and every cargo start.
    let off = || cancel.load(Ordering::Relaxed) || !(machine.allowed)(repo);
    if off() {
        return fail("the app seed was switched off".to_owned());
    }
    remove_part(repo, &folder, "next");
    let next = folder.join("next");
    let next_text = next.to_string_lossy().into_owned();
    if let Err(e) = git(
        repo,
        &[
            "worktree",
            "add",
            "--detach",
            "--no-checkout",
            &next_text,
            &head,
        ],
    ) {
        return fail(e);
    }
    // Files are written only after git read the config from inside the folder
    // (the same order the app uses for a worker's folder).
    if off() {
        return fail("the app seed was switched off".to_owned());
    }
    if let Err(e) = git(&next, &["reset", "--hard", "-q"]) {
        return fail(e);
    }
    if off() {
        return fail("the app seed was switched off".to_owned());
    }
    if let Err(e) = build(&next, &commands, cancel) {
        return fail(e);
    }
    let bytes = folder_bytes_until(&next.join("target"), || false).0;
    if bytes > CAP {
        return fail(format!(
            "it is {} and the cap is {}",
            disk_space(bytes),
            disk_space(CAP)
        ));
    }
    if cancel.load(Ordering::Relaxed) || !(machine.allowed)(repo) {
        return fail("the app seed was switched off".to_owned());
    }
    // Swap. First the copies that read the seed end, and no new one starts
    // until the swap is over; `old` is then deleted with nobody reading.
    let Some(_swap) = begin_swap(repo, cancel, SWAP_WAIT) else {
        return fail("a copy is still reading the seed, the swap was not made".to_owned());
    };
    // The old seed is set aside, not deleted, and is put back if the
    // new one cannot be moved in. Nothing is lost when a file is locked.
    let current = folder.join("current");
    let old = folder.join("old");
    if off() {
        return fail("the app seed was switched off".to_owned());
    }
    remove_part(repo, &folder, "old");
    let had_old = std::fs::symlink_metadata(&current).is_ok();
    if had_old {
        let moved = git(
            repo,
            &[
                "worktree",
                "move",
                &current.to_string_lossy(),
                &old.to_string_lossy(),
            ],
        );
        if let Err(e) = moved {
            return fail(format!("the old seed is in use, kept: {e}"));
        }
    }
    let _ = std::fs::remove_file(folder.join("finished.json"));
    if off() {
        // Put the old seed back; the new build is dropped.
        if had_old {
            let _ = git(
                repo,
                &[
                    "worktree",
                    "move",
                    &old.to_string_lossy(),
                    &current.to_string_lossy(),
                ],
            );
        }
        return fail("the app seed was switched off".to_owned());
    }
    if let Err(e) = git(
        repo,
        &["worktree", "move", &next_text, &current.to_string_lossy()],
    ) {
        if had_old {
            let back = git(
                repo,
                &[
                    "worktree",
                    "move",
                    &old.to_string_lossy(),
                    &current.to_string_lossy(),
                ],
            );
            if let (true, Some(m)) = (back.is_ok(), &old_marker) {
                let _ = write_json(&folder.join("finished.json"), m);
            }
        }
        remove_part(repo, &folder, "next");
        return Report::Failed(format!(
            "managed seed: could not put the build in place, old seed kept: {e}"
        ));
    }
    let done = Marker {
        commit: head,
        lock,
        finished: (machine.now)(),
        bytes,
    };
    let _ = write_json(&folder.join("finished.json"), &done);
    let _ = write_json(&folder.join("attempt.json"), &Attempt { at: now, ok: true });
    remove_part(repo, &folder, "old");
    Report::Built(format!(
        "managed seed: built {} ({})",
        &done.commit[..done.commit.len().min(8)],
        disk_space(bytes)
    ))
}

/// Switch off: deletes the seed of one repo. Only the repo's own seed folder,
/// and only when it is directly inside `root`.
#[cfg(test)]
pub fn delete(repo: &Path, root: &Path) {
    delete_after(repo, root, Vec::new());
}

/// `delete`, after the builds `switch_off` stopped have ended. If a newer
/// build of the repo has started meanwhile (switched off, then on again), it
/// owns the folder now and nothing is deleted. The repo is marked "deleting"
/// under the lock, then the lock is let go: the recursive delete can take
/// minutes and must not hold up `kick`, which runs on the UI thread.
pub fn delete_after(repo: &Path, root: &Path, stopped: Vec<std::sync::Arc<AtomicBool>>) {
    delete_hooked(repo, root, stopped, &|| {}, &kick);
}

fn delete_hooked(
    repo: &Path,
    root: &Path,
    stopped: Vec<std::sync::Arc<AtomicBool>>,
    during: &dyn Fn(),
    again: &dyn Fn(PathBuf, Vec<PathBuf>),
) {
    // No time limit: a build that was told to stop ends (the process tree is
    // killed), and only then is its folder deleted. This runs on a thread of
    // its own, never the window thread.
    while running()
        .iter()
        .any(|(_, f)| stopped.iter().any(|s| std::sync::Arc::ptr_eq(s, f)))
    {
        std::thread::sleep(Duration::from_millis(200));
    }
    let id = repo_id(repo);
    {
        let hold = running();
        if hold.iter().any(|(i, _)| *i == id) {
            return;
        }
        // Switched on again meanwhile (by any project that holds the repo):
        // the seed is wanted, nothing is deleted. Asked under the lock, right
        // before the delete is marked.
        if allowed(repo) {
            return;
        }
        deleting().push((id.clone(), None));
    }
    during();
    delete_now(repo, root);
    // A start that came during the delete was kept: it runs now.
    let later = {
        let mut list = deleting();
        let at = list.iter().position(|(i, _)| *i == id);
        at.and_then(|at| list.remove(at).1)
    };
    if let Some((path, workers)) = later {
        again(path, workers);
    }
}

/// Repos whose seed folder is being deleted now. Lock order: `running`, then
/// this one.
static DELETING: std::sync::Mutex<Vec<Deleting>> = std::sync::Mutex::new(Vec::new());

/// A repo being deleted, and the one start (repo, worker folders) that came
/// meanwhile and waits for the end.
type Deleting = (String, Option<(PathBuf, Vec<PathBuf>)>);

fn deleting() -> std::sync::MutexGuard<'static, Vec<Deleting>> {
    DELETING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Copies that read the finished seed now, by repo id; and the repos whose
/// seed is being swapped. A swap waits for the readers and no reader starts
/// during it, so a copy never sees a folder change under it.
type Readers = Vec<(String, usize, bool)>;

static READERS: std::sync::Mutex<Readers> = std::sync::Mutex::new(Vec::new());

fn readers() -> std::sync::MutexGuard<'static, Readers> {
    READERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A worker's copy from the seed is under way; it ends with the guard.
pub struct ReadGuard(String);

impl Drop for ReadGuard {
    fn drop(&mut self) {
        if let Some(entry) = readers().iter_mut().find(|(i, _, _)| *i == self.0) {
            entry.1 = entry.1.saturating_sub(1);
        }
    }
}

/// `None` while the seed is being swapped. Take it before looking for the
/// source and keep it until the copy is over.
pub fn read_guard(repo: &Path) -> Option<ReadGuard> {
    let id = repo_id(repo);
    let mut list = readers();
    match list.iter_mut().find(|(i, _, _)| *i == id) {
        Some((_, _, true)) => return None,
        Some(entry) => entry.1 += 1,
        None => list.push((id.clone(), 1, false)),
    }
    Some(ReadGuard(id))
}

struct SwapGuard(String);

impl Drop for SwapGuard {
    fn drop(&mut self) {
        if let Some(entry) = readers().iter_mut().find(|(i, _, _)| *i == self.0) {
            entry.2 = false;
        }
    }
}

/// Waits (until `cancel`, or `wait` is over) for the copies that read the
/// seed to end, then keeps new ones out until the guard is dropped.
fn begin_swap(repo: &Path, cancel: &AtomicBool, wait: Duration) -> Option<SwapGuard> {
    let id = repo_id(repo);
    let began = std::time::Instant::now();
    loop {
        {
            let mut list = readers();
            if !list.iter().any(|(i, _, _)| *i == id) {
                list.push((id.clone(), 0, false));
            }
            if let Some(entry) = list.iter_mut().find(|(i, _, _)| *i == id)
                && entry.1 == 0
            {
                entry.2 = true;
                return Some(SwapGuard(id));
            }
        }
        if cancel.load(Ordering::Relaxed) || began.elapsed() > wait {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Takes the place of a build for `id`: `None` while its folder is being
/// deleted. Never waits for a delete.
#[cfg(test)]
fn claim(id: &str) -> Option<std::sync::Arc<AtomicBool>> {
    claim_or_wait(id, None)
}

/// `claim`; while the folder is being deleted the start is not dropped: `wait`
/// is kept (the newest one) and run when the delete ends. Both are decided
/// under the locks, so a start cannot fall between the end of a delete and
/// the note of it.
fn claim_or_wait(
    id: &str,
    wait: Option<(&Path, &[PathBuf])>,
) -> Option<std::sync::Arc<AtomicBool>> {
    let mut list = running();
    if let Some(entry) = deleting().iter_mut().find(|(i, _)| i == id) {
        if let Some((path, workers)) = wait {
            entry.1 = Some((path.to_path_buf(), workers.to_vec()));
        }
        return None;
    }
    let flag = std::sync::Arc::new(AtomicBool::new(false));
    list.push((id.to_owned(), flag.clone()));
    Some(flag)
}

fn delete_now(repo: &Path, root: &Path) {
    let folder = seed_folder(root, repo);
    if !folder.exists() {
        return;
    }
    let (Ok(real), Ok(real_root)) = (folder.canonicalize(), root.canonicalize()) else {
        return;
    };
    if real.parent() != Some(real_root.as_path()) {
        return;
    }
    // The marker goes first: a seed that is half deleted is never finished.
    let _ = std::fs::remove_file(folder.join("finished.json"));
    remove_part(repo, &folder, "next");
    remove_part(repo, &folder, "old");
    remove_part(repo, &folder, "current");
    for file in [
        "finished.json",
        "attempt.json",
        "finished.tmp",
        "attempt.tmp",
    ] {
        let _ = std::fs::remove_file(folder.join(file));
    }
    // Empty now, or `remove_dir` refuses: never a recursive delete here.
    let _ = std::fs::remove_dir(&folder);
}

/// The switch turned off, as far as it can be done from the repo path alone:
/// the setting is dropped and a running build is stopped at once (unless
/// another project still has it on: then nothing is done); with the
/// seeds folder known, the seed is deleted in the background afterwards.
pub fn turn_off(repo: &Path, root: Option<PathBuf>, on_elsewhere: bool) {
    // The seed is kept per repo path, not per project: while another project
    // still has the switch on, its setting, its build and its seed stay.
    if on_elsewhere {
        return;
    }
    set_allowed(repo, false);
    let stopped = switch_off(repo);
    if let Some(root) = root {
        let repo = repo.to_path_buf();
        std::thread::spawn(move || delete_after(&repo, &root, stopped));
    }
}

/// From every (repo path, switch) of every project: the repos that are off
/// in all of them, once each. A repo held by two projects, on in one, is not
/// in the list.
pub fn off_repos(all: &[(PathBuf, bool)]) -> Vec<PathBuf> {
    let mut off: Vec<PathBuf> = Vec::new();
    for (path, _) in all.iter().filter(|(_, on)| !on) {
        let id = repo_id(path);
        let held_on = all.iter().any(|(p, on)| *on && repo_id(p) == id);
        if !held_on && !off.iter().any(|p| repo_id(p) == id) {
            off.push(path.clone());
        }
    }
    off
}

/// The start-up pass: the seed of every repo that has the switch off is
/// deleted (a delete that a crash or a quit cut short). Run on a thread of
/// its own.
pub fn clean_off(repos: Vec<PathBuf>, root: &Path) {
    // `delete_after` asks `allowed` once more for each, so a repo that is on
    // in another project is never deleted here.
    for repo in repos {
        delete_after(&repo, root, Vec::new());
    }
}

/// Size and age for the Settings line.
pub fn status_line(repo: &Path, root: &Path) -> String {
    let folder = seed_folder(root, repo);
    match marker(&folder) {
        Some(m) => {
            let age = now_secs().saturating_sub(m.finished);
            let age = if age < 3600 {
                format!("{} min", age / 60)
            } else if age < 86_400 {
                format!("{} h", age / 3600)
            } else {
                format!("{} days", age / 86_400)
            };
            format!("App seed: {}, built {age} ago", disk_space(m.bytes))
        }
        None => "App seed: not built yet".to_owned(),
    }
}

// ---- running the real build --------------------------------------------

/// Runs each command in turn in `cwd` with the rules of an agent's start.
pub fn run_build(cwd: &Path, commands: &[Vec<String>], cancel: &AtomicBool) -> Result<(), String> {
    for words in commands {
        // Switched off between two commands: the next one is not started.
        if cancel.load(Ordering::Relaxed) {
            return Err("the app seed was switched off".to_owned());
        }
        let Some((program, args)) = words.split_first() else {
            continue;
        };
        // Only the detected build tool ever runs (see `commands`).
        if program != "cargo" {
            return Err(format!("{program}: not a build tool the app knows"));
        }
        let mut command = std::process::Command::new("cargo");
        command
            .args(args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            // Never piped: nobody reads it here, and a full pipe would stop cargo.
            .stderr(std::process::Stdio::null())
            // Same as an agent's start: no token, not seen as nested, and the
            // target stays inside the folder.
            .env_remove("SUGENTO_TOKEN")
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            // The seed's own target folder, whatever the repo's cargo config
            // says: an environment variable beats `build.target-dir`.
            .env("CARGO_TARGET_DIR", cwd.join("target"))
            .env("CARGO_BUILD_TARGET_DIR", cwd.join("target"))
            .env("GIT_TERMINAL_PROMPT", "0")
            .envs(crate::runner::build_cache::vars(cwd));
        low_priority(&mut command);
        run_one(command, &words.join(" "), cancel, crate::seed::MARGIN, cwd)?;
    }
    Ok(())
}

/// Runs one prepared command to its end, or stops it with everything it
/// started (rustc, build scripts, the linker) when `cancel` is set, the build
/// limit passes, or the free disk space falls under `margin` (looked at every
/// few seconds; `0` looks at nothing). It runs in the same process-tree
/// handle agents use (`runner::tree`): a job object on Windows, a process
/// group elsewhere, so nothing is left writing into the folder.
fn run_one(
    command: std::process::Command,
    label: &str,
    cancel: &AtomicBool,
    margin: u64,
    place: &Path,
) -> Result<(), String> {
    use crate::runner::tree::{Tree, ended};
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let tree = Tree::default();
        let mut command = tokio::process::Command::from(command);
        let mut child = tree
            .spawn(&mut command)
            .map_err(|e| format!("{label}: {e}"))?;
        below_normal(&child);
        let began = std::time::Instant::now();
        let mut looked = began;
        let stop = |why: String| async {
            tree.kill();
            ended(vec![tree.clone()]).await;
            Err(why)
        };
        loop {
            if let Ok(status) = tokio::time::timeout(Duration::from_millis(100), child.wait()).await
            {
                return match status {
                    Ok(s) if s.success() => Ok(()),
                    Ok(s) => Err(format!("`{label}` ended with {s}")),
                    Err(e) => Err(e.to_string()),
                };
            }
            if cancel.load(Ordering::Relaxed) || began.elapsed() > BUILD_LIMIT {
                return stop(format!("`{label}` was stopped")).await;
            }
            if margin > 0 && looked.elapsed() >= Duration::from_secs(3) {
                looked = std::time::Instant::now();
                if crate::seed::free_bytes(place).is_some_and(|free| free < margin) {
                    return stop(format!("`{label}` was stopped: the disk is nearly full")).await;
                }
            }
        }
    })
}

/// Lowers the priority of the build (a child of it inherits that). On Unix
/// this is done before the start, in `low_priority`.
fn below_normal(child: &tokio::process::Child) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            BELOW_NORMAL_PRIORITY_CLASS, SetPriorityClass,
        };
        if let Some(handle) = child.raw_handle() {
            // SAFETY: the handle is live; the child owns it.
            unsafe { SetPriorityClass(handle as _, BELOW_NORMAL_PRIORITY_CLASS) };
        }
    }
    #[cfg(not(windows))]
    let _ = child;
}

fn low_priority(command: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: only lowers the priority of the child before it starts.
        unsafe {
            command.pre_exec(|| {
                libc::nice(10);
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = command;
}

struct Unlisted(std::sync::Arc<AtomicBool>);

impl Drop for Unlisted {
    fn drop(&mut self) {
        running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &self.0));
    }
}

/// Starts one try in the background and returns at once. Logs one line.
pub fn kick(repo: PathBuf, workers: Vec<PathBuf>) {
    // The repo's setting as it is now, not as a caller saw it earlier.
    if !allowed(&repo) {
        return;
    }
    let Some(root) = root() else { return };
    let Some(cancel) = claim_or_wait(&repo_id(&repo), Some((&repo, &workers))) else {
        return;
    };
    let flag = cancel.clone();
    let spawned = std::thread::Builder::new()
        .name("managed-seed".to_owned())
        .spawn(move || {
            // Leaves the list even if the build panics: a delete waits on it.
            let _listed = Unlisted(flag.clone());
            let report = refresh(&repo, &root, &workers, &Machine::real(), &run_build, &flag);
            match report {
                Report::Skipped(line) | Report::Failed(line) | Report::Built(line) => {
                    eprintln!("sugento: {line}");
                    crate::store::log_line("managed-seed.log", &line);
                }
                Report::NotDue => {}
            }
        });
    if spawned.is_err() {
        running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &cancel));
    }
}

#[cfg(test)]
mod tests;
