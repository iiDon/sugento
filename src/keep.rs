//! When a pull request merges: may its worker and folder be removed?
//!
//! `reason` decides and is pure. `look` collects what git knows about the
//! folder. When git cannot say, or takes too long, everything is kept.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::model::PrInfo;

/// A message from the lead this recent may still be what the worker is about
/// to do.
const FRESH: u64 = 300;

/// A git call that takes longer than this (a hung remote, say) is given up.
/// Unit tests run real git on a machine that may be loaded; there a slow
/// call must not be mistaken for a hung one (the hang itself is tested with
/// its own short limit in `a_git_call_that_hangs_is_given_up`).
const GIT_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 600 } else { 30 });

/// What a look at the worker's folder found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Work {
    /// Everything in it is on the remote.
    #[default]
    None,
    Unpushed,
    /// Git could not say.
    Unknown,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Facts {
    pub work: Work,
    /// An open pull request from another branch of the worktree.
    pub other_pr: Option<u64>,
    pub unread_mail: bool,
    pub fresh_task: bool,
    pub busy: bool,
}

/// Why the worker stays after pull request `merged`; none to ship it.
pub fn reason(merged: u64, facts: Facts) -> Option<String> {
    let why = match facts.work {
        // Work that exists nowhere else comes before everything.
        Work::Unpushed => "has unpushed work".to_owned(),
        Work::Unknown => "its folder could not be checked".to_owned(),
        Work::None => {
            if let Some(other) = facts.other_pr {
                format!("still has PR #{other} open")
            } else if facts.unread_mail {
                "has unread messages".to_owned()
            } else if facts.fresh_task {
                "its team lead just sent it more".to_owned()
            } else if facts.busy {
                "still working".to_owned()
            } else {
                return None;
            }
        }
    };
    Some(format!("PR #{merged} merged; {why}"))
}

/// Was the lead's last message (`sent`, 0 for none) recent, or sent after the
/// worker's last turn ended (`ended`, 0 for unknown)?
pub fn fresh_task(sent: u64, ended: u64, now: u64) -> bool {
    sent > 0 && (now.saturating_sub(sent) < FRESH || (ended > 0 && sent > ended))
}

/// Tests use plain git for their local fixtures, except the one that sets
/// `REAL_SETUP` to prove the refusal.
fn real_setup() -> bool {
    #[cfg(test)]
    {
        REAL_SETUP.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        true
    }
}

fn plain(folder: &Path) -> Command {
    #[cfg(test)]
    {
        crate::safe_git::plain_for_tests(folder)
    }
    #[cfg(not(test))]
    {
        crate::safe_git::command(folder)
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: use the app's real hardened setup on this thread.
    static REAL_SETUP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn git(folder: &Path, args: &[&str]) -> Result<String, String> {
    git_with(folder, args, &[])
}

fn git_with(folder: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<String, String> {
    // A call that reaches a remote may not use a local-path remote, so a
    // failure there is "unknown" and the work is kept. The tests use local
    // remotes, so they take plain git, except the one that sets `REAL_SETUP`
    // to prove the refusal.
    let network = matches!(args.first(), Some(&"ls-remote" | &"fetch" | &"push"));
    // For `ls-remote <remote> <refs>`, as for safe_git::fetch_head, the
    // repo's config plays no part in it (only the remote's URL is read).
    let (mut command, args) = match args {
        ["ls-remote", remote, rest @ ..] if real_setup() => {
            (crate::safe_git::ls_remote(folder, remote), rest)
        }
        _ if real_setup() => (crate::safe_git::command(folder), args),
        _ => (plain(folder), args),
    };
    command.args(args);
    command.envs(env.iter().copied());
    let result = run(command, GIT_LIMIT);
    if network && let Err(error) = &result {
        // Not silent: the work is kept, and this says why.
        eprintln!(
            "sugento: git {} failed in {}, work is kept: {}",
            args.first().unwrap_or(&""),
            folder.display(),
            error.trim()
        );
    }
    result
}

/// Bound the isolated fetch by the same timeout as the other git calls.
pub(crate) fn run_fetch(command: Command) -> Result<String, String> {
    run(command, GIT_LIMIT)
}

/// Runs a command and gives up on it after `limit`. Its output goes to files
/// in a private folder, not pipes: a helper git started and left behind cannot
/// hold anything of ours open, and no thread is left waiting. The folder is
/// new and ours alone, so nobody can aim a link at a file of the user's.
fn run(command: Command, limit: Duration) -> Result<String, String> {
    run_in(&std::env::temp_dir(), command, limit)
}

/// `run` with its private folder made inside `base` (tests use their own).
fn run_in(base: &Path, mut command: Command, limit: Duration) -> Result<String, String> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let deadline = Instant::now() + limit;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let dir = base.join(format!(
        "sugento-git-{}-{}-{nanos}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    #[allow(unused_mut)] // only used on Unix
    let mut make = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    if let Err(error) = make.create(&dir) {
        return Err(error.to_string());
    }
    let result = (|| {
        let file = |name: &str| {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            options
                .open(dir.join(name))
                .map_err(|error| error.to_string())
        };
        let mut child = command
            .stdin(Stdio::null())
            .stdout(file("out")?)
            .stderr(file("err")?)
            .spawn()
            .map_err(|error| error.to_string())?;
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err("took too long".to_owned());
            }
            thread::sleep(Duration::from_millis(5));
        };
        let name = if status.success() { "out" } else { "err" };
        let text = std::fs::read(dir.join(name)).map_err(|error| error.to_string())?;
        let text = String::from_utf8_lossy(&text).into_owned();
        if status.success() {
            Ok(text)
        } else {
            Err(text)
        }
    })();
    // `command` still holds the open output files (it keeps the handles we gave
    // it), and Windows cannot remove a folder with an open file in it. Close
    // them first, or every call leaves an empty folder behind.
    drop(command);
    // A helper git left behind may still hold a file; that is only litter, and
    // `remove_old_folders` clears the empty folders at the next start.
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// How old an empty `sugento-git-*` folder must be before it is removed, so a
/// folder another running copy of the app just made is never touched.
const OLD: Duration = Duration::from_secs(300);

/// Is this folder name one `run` makes: `sugento-git-<pid>-<count>-<nanos>`?
fn ours(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("sugento-git-") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('-').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// At app start: removes old EMPTY `sugento-git-*` folders from `temp` that an
/// earlier run left behind. Only empty ones (`remove_dir` refuses any other),
/// never through a link, and every error is ignored.
pub fn remove_old_folders(temp: &Path) {
    remove_folders_older_than(temp, OLD);
}

fn remove_folders_older_than(temp: &Path, min_age: Duration) {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(ours) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        // `symlink_metadata` does not follow: a link is not a directory here.
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        let old = meta
            .modified()
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age >= min_age);
        if old {
            let _ = std::fs::remove_dir(&path);
        }
    }
}

/// Looks at the worker's folder. `others` are the branches of other cards.
/// Returns what it found and an open pull request from another of its
/// branches. This runs git: never call it on the UI thread.
pub fn look(folder: &Path, branch: &str, others: &[String], prs: &[PrInfo]) -> (Work, Option<u64>) {
    let Ok(branches) = branches(folder, branch, others) else {
        return (Work::Unknown, None);
    };
    let other = prs
        .iter()
        .filter(|pr| pr.state == "OPEN" && branches.contains(&pr.branch))
        .map(|pr| pr.number)
        .max();
    let merged: Vec<String> = prs
        .iter()
        .filter(|pr| pr.state == "MERGED" && branches.contains(&pr.branch))
        .map(|pr| format!("refs/pull/{}/head", pr.number))
        .collect();
    let work = match unpushed(folder, &branches, &merged) {
        Ok(false) => Work::None,
        Ok(true) => Work::Unpushed,
        Err(_) => Work::Unknown,
    };
    (work, other)
}

/// The local branches this worktree has been on, and those pointing at a
/// commit it has been on: `git branch` leaves no other trace. A branch the
/// user made by hand at such a commit counts too, which errs on keeping.
fn branches(folder: &Path, own: &str, others: &[String]) -> Result<Vec<String>, String> {
    // In a plain folder git would answer for a repo further up.
    let top = git(folder, &["rev-parse", "--show-toplevel"])?;
    let same = |path: &Path| path.canonicalize().map_err(|error| error.to_string());
    if same(Path::new(top.trim()))? != same(folder)? {
        return Err("not the top of a worktree".to_owned());
    }
    // The reflog of HEAD is the worktree's own.
    let log = git(folder, &["log", "-g", "--format=%H %gs", "HEAD"])?;
    if log.trim().is_empty() {
        // Without a reflog nothing says where the worktree started.
        return Err("no reflog".to_owned());
    }
    let (commits, moves): (Vec<&str>, Vec<&str>) =
        log.lines().filter_map(|line| line.split_once(' ')).unzip();
    // The commit it started from is the user's: a branch there is theirs.
    let start = commits.last().copied();
    let commits: HashSet<&str> = commits
        .into_iter()
        .filter(|id| Some(*id) != start)
        .collect();
    let mut been: Vec<&str> = moves
        .into_iter()
        .filter_map(|line| line.strip_prefix("checkout: moving from "))
        .filter_map(|line| line.split_once(" to "))
        .flat_map(|(from, to)| [from, to])
        .collect();
    let head = git(folder, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    been.push(head.trim());
    been.push(own);
    // The branch of the main checkout is the user's, even at such a commit.
    let trees = git(folder, &["worktree", "list", "--porcelain"])?;
    let users = trees
        .lines()
        .take_while(|line| !line.is_empty())
        .find_map(|line| line.strip_prefix("branch refs/heads/"));
    let local = git(
        folder,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/heads",
        ],
    )?;
    Ok(local
        .lines()
        .filter_map(|line| line.split_once(" refs/heads/"))
        .filter(|(tip, name)| {
            been.contains(name) || (commits.contains(tip) && users != Some(*name))
        })
        .map(|(_, name)| name)
        .filter(|name| *name == own || !others.iter().any(|other| other == name))
        .map(str::to_owned)
        .collect())
}

/// Uncommitted or untracked files, or commits the remote does not have.
fn unpushed(folder: &Path, branches: &[String], merged: &[String]) -> Result<bool, String> {
    let status = [
        "status",
        "--porcelain=v2",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ];
    let changes = git(folder, &status)?;
    if !changes.is_empty() && !only_pulled_lfs(folder, &changes) {
        return Ok(true);
    }
    let refs: Vec<String> = branches
        .iter()
        .map(|name| format!("refs/heads/{name}"))
        .collect();
    let ahead = |pushed: &[&str]| -> Result<bool, String> {
        let mut args = vec!["rev-list", "--count", "HEAD"];
        args.extend(refs.iter().map(String::as_str));
        args.extend(["--not", "--remotes"]);
        args.extend(pushed);
        Ok(git(folder, &args)?.trim() != "0")
    };
    if !ahead(&[])? {
        return Ok(false);
    }
    // After a squash merge the branch may be gone on the remote, but GitHub
    // still holds the pull request's commits.
    if merged.is_empty() {
        return Ok(true);
    }
    let mut args = vec!["ls-remote", "origin"];
    args.extend(merged.iter().map(String::as_str));
    let Ok(found) = git(folder, &args) else {
        return Ok(true);
    };
    let heads: Vec<&str> = found
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|id| git(folder, &["cat-file", "-e", &format!("{id}^{{commit}}")]).is_ok())
        .collect();
    ahead(&heads)
}

/// "1 unpushed commit", "2 unpushed commits".
fn count(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Is this folder directly inside the `.sugento-worktrees` folder next to the
/// repo, and a real folder (not a link)? Nothing else is ever removed.
pub(crate) fn in_worktrees(repo: &Path, worktree: &Path) -> bool {
    let Some(root) = repo
        .parent()
        .map(|dir| dir.join(".sugento-worktrees"))
        .and_then(|root| root.canonicalize().ok())
    else {
        return false;
    };
    let inside = worktree
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .is_some_and(|parent| parent == root);
    let real = std::fs::symlink_metadata(worktree).is_ok_and(|meta| {
        meta.is_dir() && !meta.file_type().is_symlink() && !crate::github::is_reparse(&meta)
    });
    inside && real
}

/// Files git ignores (build output, caches) do not block removal, by the
/// rule fixed for #80: they can be made again, and a worker keeps nothing that
/// matters in them. `git worktree remove` deletes them with the folder.
///
/// Why this worktree may not be removed now: it must be fully pushed (HEAD is
/// the remote branch) and clean (nothing uncommitted, nothing untracked that
/// git does not ignore). Checked at the moment of removal. Runs git: never
/// call it on the UI thread.
/// `merged_pr` is the pull request that merged, if any: after a squash merge the
/// branch is gone from the remote, and HEAD counts as pushed when it is in that
/// pull request's head.
pub fn blocker(worktree: &Path, branch: &str, merged_pr: Option<u64>) -> Option<String> {
    let unknown = || Some("could not be checked".to_owned());
    let Ok(top) = git(worktree, &["rev-parse", "--show-toplevel"]) else {
        return unknown();
    };
    let same = |path: &Path| path.canonicalize().ok();
    if same(Path::new(top.trim())) != same(worktree) || same(worktree).is_none() {
        return unknown();
    }
    if let Some(why) = unfinished(worktree, branch) {
        return Some(why);
    }
    // Tracked files that changed. Untracked ones are looked for below.
    let Ok(changes) = git(
        worktree,
        &["status", "--porcelain=v1", "--untracked-files=no"],
    ) else {
        return unknown();
    };
    // Untracked files, hidden only by a `.gitignore` in the tree. The repo's
    // own `core.excludesFile` and `.git/info/exclude` are not honoured: a
    // worker could hide its work there. (The user's global ignore is not
    // either, which only keeps more folders.)
    // An untracked `.gitignore` could hide itself and its whole folder (a
    // `*` in it), so such a file is itself unsaved work, and is not obeyed.
    // Not counted: one inside a folder the tracked rules already ignore
    // (pytest, mypy, ruff and venv write their own). With `--directory` git
    // lists such a folder as one entry (ending in `/`) and does not look
    // inside it, so `target/` and `node_modules/` are not walked.
    let Ok(ignored) = git(
        worktree,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-per-directory=.gitignore",
            "--directory",
        ],
    ) else {
        return unknown();
    };
    let hiding = ignored
        .lines()
        .filter(|line| {
            // Git on Windows and macOS obeys `.GITIGNORE` too.
            !line.ends_with('/')
                && line
                    .rsplit('/')
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case(".gitignore"))
        })
        .count() as u64;
    if hiding > 0 {
        return Some(format!(
            "{} not saved or not committed",
            count(hiding, "file", "files")
        ));
    }
    let Ok(untracked) = git(
        worktree,
        &["ls-files", "--others", "--exclude-per-directory=.gitignore"],
    ) else {
        return unknown();
    };
    let files = changes
        .lines()
        .chain(untracked.lines())
        .filter(|line| !line.is_empty())
        .count() as u64;
    if files > 0 {
        return Some(format!(
            "{} not saved or not committed",
            count(files, "file", "files")
        ));
    }
    let Ok(head) = git(worktree, &["rev-parse", "HEAD"]) else {
        return unknown();
    };
    let head = head.trim();
    let name = format!("refs/heads/{branch}");
    let Ok(found) = git(worktree, &["ls-remote", "origin", &name]) else {
        return Some("the remote could not be reached".to_owned());
    };
    let remote = found
        .lines()
        .find_map(|line| line.split_whitespace().next())
        .map(str::to_owned);
    if remote.as_deref() == Some(head) {
        return None;
    }
    if let Some(number) = merged_pr
        && in_pull_request(worktree, head, number)
    {
        return None;
    }
    // Not the same: say how far ahead it is, as far as git can tell.
    let ahead = |args: &[&str]| -> Option<u64> { git(worktree, args).ok()?.trim().parse().ok() };
    if remote.is_none() {
        return Some("its branch is not on the remote".to_owned());
    }
    let n = remote
        .as_ref()
        .and_then(|id| ahead(&["rev-list", "--count", &format!("{id}..HEAD")]))
        .or_else(|| ahead(&["rev-list", "--count", "HEAD", "--not", "--remotes"]));
    Some(match n {
        Some(n) if n > 0 => count(n, "unpushed commit", "unpushed commits"),
        _ => "HEAD is not the remote branch".to_owned(),
    })
}

/// Is `head` in the head of pull request `number` on the remote? GitHub keeps
/// those commits after a squash merge deletes the branch.
fn in_pull_request(worktree: &Path, head: &str, number: u64) -> bool {
    let name = format!("refs/pull/{number}/head");
    let Ok(found) = git(worktree, &["ls-remote", "origin", &name]) else {
        return false;
    };
    let Some(id) = found
        .lines()
        .find_map(|line| line.split_whitespace().next())
    else {
        return false;
    };
    git(worktree, &["merge-base", "--is-ancestor", head, id]).is_ok()
}

/// The branch a stash message names: "WIP on <branch>: ..." or
/// "On <branch>: ...". A branch name cannot hold a colon or a space, so the
/// first colon ends it. `None` when the message names no branch we can match:
/// a custom one (made by `git stash store`) or a detached HEAD ("(no branch)").
/// The caller keeps the folder for those: it cannot tell whose they are.
fn stash_branch(message: &str) -> Option<&str> {
    let rest = message
        .strip_prefix("WIP on ")
        .or_else(|| message.strip_prefix("On "))?;
    let (name, _) = rest.split_once(':')?;
    (!name.is_empty() && name != "(no branch)").then_some(name)
}

/// How many stash entries may be this worktree's: made on `own` or on a
/// branch this worktree has been on (its HEAD reflog is its own), or ones
/// whose message names no branch. Entries of other branches, made in other
/// worktrees or the main checkout, are not this folder's business. An empty
/// HEAD reflog (turned off or expired) is an error: we cannot tell, so keep.
fn own_stashes(worktree: &Path, own: &str) -> Result<u64, String> {
    let mut names: Vec<String> = vec![own.to_owned()];
    let head = git(worktree, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    names.push(head.trim().to_owned());
    // Without its own reflog, `log -g HEAD` quietly reads the branch's one,
    // which has no checkouts: ask git first if HEAD's own is there.
    git(worktree, &["reflog", "exists", "HEAD"]).map_err(|_| "no HEAD reflog".to_owned())?;
    let log = git(worktree, &["log", "-g", "--format=%gs", "HEAD"])?;
    for line in log.lines() {
        let moved = line
            .strip_prefix("checkout: moving from ")
            .and_then(|line| line.split_once(" to "));
        // `git branch -m` while on it: "Branch: renamed refs/heads/a to refs/heads/b".
        let renamed = line
            .strip_prefix("Branch: renamed refs/heads/")
            .or_else(|| line.strip_prefix("branch: renamed refs/heads/"))
            .and_then(|line| line.split_once(" to refs/heads/"));
        if let Some((from, to)) = moved.or(renamed) {
            names.extend([from.to_owned(), to.to_owned()]);
        }
    }
    let stashes = git(worktree, &["log", "-g", "--format=%gs", "refs/stash"])?;
    Ok(stashes
        .lines()
        .filter(|line| stash_branch(line).is_none_or(|name| names.iter().any(|seen| seen == name)))
        .count() as u64)
}

/// A stash entry made on this worktree's branches, or a merge, rebase,
/// cherry-pick or revert that is not finished: work that `status` does not
/// show.
fn unfinished(worktree: &Path, branch: &str) -> Option<String> {
    let unknown = || Some("could not be checked".to_owned());
    // Stash entries are shared by all worktrees of the repo (and live in the
    // repo, so they survive the folder). Only those made on a branch this
    // worktree has been on keep it: one old stash must not keep every folder.
    match git(worktree, &["rev-parse", "--verify", "-q", "refs/stash"]) {
        Ok(_) => match own_stashes(worktree, branch) {
            Ok(0) => {}
            Ok(n) => {
                return Some(format!(
                    "{} saved on its branch",
                    count(n, "stash entry", "stash entries")
                ));
            }
            Err(_) => return unknown(),
        },
        // `-q` makes a missing ref a plain failure with no message.
        Err(error) if !error.trim().is_empty() => return unknown(),
        Err(_) => {}
    }
    let Ok(dir) = git(worktree, &["rev-parse", "--absolute-git-dir"]) else {
        return unknown();
    };
    let dir = PathBuf::from(dir.trim());
    for (name, what) in [
        ("MERGE_HEAD", "a merge is not finished"),
        ("rebase-merge", "a rebase is not finished"),
        ("rebase-apply", "a rebase is not finished"),
        ("CHERRY_PICK_HEAD", "a cherry-pick is not finished"),
        ("REVERT_HEAD", "a revert is not finished"),
    ] {
        if dir.join(name).exists() {
            return Some(what.to_owned());
        }
    }
    None
}

/// Removes the worker's folder when, and only when, it is inside the worktrees
/// folder and `blocker` finds nothing. `Err` is the reason to show on the
/// card, as "kept: ...". Never forces. Runs git: not on the UI thread.
pub fn remove_if_clean(
    repo: &Path,
    worktree: &Path,
    branch: &str,
    merged_pr: Option<u64>,
) -> Result<(), String> {
    if !worktree.exists() {
        return Ok(());
    }
    if !in_worktrees(repo, worktree) {
        return Err("kept: it is not in the worktrees folder".to_owned());
    }
    if let Some(why) = blocker(worktree, branch, merged_pr) {
        return Err(format!("kept: {why}"));
    }
    let path = worktree.to_string_lossy().into_owned();
    git(repo, &["worktree", "remove", &path])
        .map(|_| ())
        .map_err(|error| {
            let line = error.lines().next().unwrap_or_default().trim();
            format!("kept: git refused ({line})")
        })
}

/// Most bytes (all files together) and time we spend hashing; over either, the
/// work is kept.
const HASH_BYTES: u64 = 1 << 30;
const HASH_TIME: Duration = Duration::from_secs(20);

/// Is every change in the folder an LFS file whose real content was pulled?
/// `changes` is `git status --porcelain=v2 -z`. The app never starts git-lfs,
/// so such a file shows as modified (pointer in the index, content on disk).
/// It counts as unchanged only when ALL of this holds for every entry, and any
/// doubt answers `false` (keep): the entry is an ordinary ".M" one (nothing
/// staged, nothing untracked, no rename); the mode is the same in HEAD, the
/// index and the folder (so a chmod or a link in its place keeps it); HEAD
/// holds a small, strictly formed pointer; and the file on disk is a plain
/// file whose size and sha256 are the pointer's.
fn only_pulled_lfs(folder: &Path, changes: &str) -> bool {
    let started = Instant::now();
    let mut left = HASH_BYTES;
    let mut any = false;
    for entry in changes.split('\0').filter(|entry| !entry.is_empty()) {
        // 1 XY sub mH mI mW hH hI path
        let f: Vec<&str> = entry.splitn(9, ' ').collect();
        let ok = f.len() == 9
            && f[0] == "1"
            && f[1] == ".M"
            && f[2] == "N..."
            && f[3] == f[4]
            && f[4] == f[5]
            && matches!(f[3], "100644" | "100755")
            && f[6] == f[7];
        if !ok || !matches_pointer(folder, f[8], started, &mut left) {
            return false;
        }
        any = true;
    }
    any
}

fn matches_pointer(folder: &Path, path: &str, started: Instant, left: &mut u64) -> bool {
    // A replace ref must not swap the pointer for something else.
    let env = [("GIT_NO_REPLACE_OBJECTS", "1")];
    let spec = format!("HEAD:{path}");
    let Ok(size) = git_with(folder, &["cat-file", "-s", &spec], &env) else {
        return false;
    };
    // A pointer is about 130 bytes; anything big is real content.
    if !size.trim().parse::<u64>().is_ok_and(|size| size <= 512) {
        return false;
    }
    let Ok(blob) = git_with(folder, &["cat-file", "blob", &spec], &env) else {
        return false;
    };
    let Some((oid, bytes)) = parse_pointer(&blob) else {
        return false;
    };
    if bytes > *left {
        return false;
    }
    *left -= bytes;
    let file = folder.join(path);
    let Ok(meta) = std::fs::symlink_metadata(&file) else {
        return false;
    };
    if !meta.is_file() || meta.len() != bytes {
        return false;
    }
    let Ok(mut open) = std::fs::File::open(&file) else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if started.elapsed() > HASH_TIME {
            return false;
        }
        match open.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                total += count as u64;
                if total > bytes {
                    return false;
                }
                hasher.update(&buffer[..count]);
            }
            Err(_) => return false,
        }
    }
    let hash: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    total == bytes && hash == oid
}

/// The oid (64 lowercase hex) and size of a git-lfs pointer; none unless the
/// text is exactly the three lines of the v1 format.
fn parse_pointer(text: &str) -> Option<(String, u64)> {
    let mut lines = text.strip_suffix('\n')?.split('\n');
    if lines.next()? != "version https://git-lfs.github.com/spec/v1" {
        return None;
    }
    let oid = lines.next()?.strip_prefix("oid sha256:")?;
    let size = lines.next()?.strip_prefix("size ")?;
    if lines.next().is_some()
        || oid.len() != 64
        || !oid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || size.is_empty()
        || !size.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((oid.to_owned(), size.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn run_leaves_no_folder_behind() {
        let base = std::env::temp_dir().join(format!("sugento-keep-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let mut command = crate::safe_git::command(&base);
        command.arg("--version");
        assert!(run_in(&base, command, Duration::from_secs(30)).is_ok());
        let mut command = crate::safe_git::command(&base);
        command.arg("no-such-command-xyz");
        assert!(run_in(&base, command, Duration::from_secs(30)).is_err());
        let left = std::fs::read_dir(&base).unwrap().count();
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(left, 0, "a sugento-git folder was left behind");
    }

    #[test]
    fn names_match_exactly() {
        assert!(ours("sugento-git-12-0-1234567"));
        assert!(!ours("sugento-git-"));
        assert!(!ours("sugento-git-12-0"));
        assert!(!ours("sugento-git-12-0-1-2"));
        assert!(!ours("sugento-git-a-0-1"));
        assert!(!ours("my-sugento-git-1-2-3"));
    }

    #[test]
    fn old_cleanup_removes_only_old_empty_ours() {
        let root = std::env::temp_dir().join(format!("sugento-keep-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let empty = root.join("sugento-git-1-2-3");
        let full = root.join("sugento-git-1-2-4");
        let other = root.join("keep-me");
        let fresh = root.join("sugento-git-9-9-9");
        for dir in [&empty, &full, &other, &fresh] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(full.join("out"), "x").unwrap();
        // Too new to touch: nothing goes.
        remove_folders_older_than(&root, Duration::from_secs(3600));
        assert!(empty.exists() && fresh.exists());
        remove_folders_older_than(&root, Duration::ZERO);
        assert!(!empty.exists());
        assert!(full.join("out").exists());
        assert!(other.exists());
        assert!(!fresh.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A repo with a pushed `task` branch, next to its bare remote.
    pub(crate) fn repo(name: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("sugento-keep-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (remote, work) = (root.join("remote"), root.join("work"));
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        git(&remote, &["init", "--bare", "-q"]).unwrap();
        git(&work, &["init", "-q", "-b", "task"]).unwrap();
        for (key, value) in [("user.name", "t"), ("user.email", "t@example.com")] {
            git(&work, &["config", key, value]).unwrap();
        }
        std::fs::write(work.join(".gitignore"), "ignored\n").unwrap();
        commit(&work, "start");
        git(&work, &["remote", "add", "origin", "../remote"]).unwrap();
        git(&work, &["push", "-q", "origin", "task"]).unwrap();
        (root, work)
    }

    /// A worktree of `work`, in the worktrees folder next to it, pushed.
    fn worktree(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let (root, work) = repo(name);
        git(
            &work,
            &[
                "remote",
                "set-url",
                "origin",
                &root.join("remote").to_string_lossy(),
            ],
        )
        .unwrap();
        let tree = root.join(".sugento-worktrees").join("wt");
        git(
            &work,
            &["worktree", "add", "-q", "-b", "wt", &tree.to_string_lossy()],
        )
        .unwrap();
        git(&tree, &["push", "-q", "origin", "wt"]).unwrap();
        (root, work, tree)
    }

    #[test]
    fn a_clean_pushed_worktree_is_removed() {
        let (root, work, tree) = worktree("rm-clean");
        // Ignored files alone do not block.
        std::fs::write(tree.join("ignored"), "x").unwrap();
        assert_eq!(remove_if_clean(&work, &tree, "wt", None), Ok(()));
        assert!(!tree.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_unpushed_commit_keeps_the_folder_with_a_reason() {
        let (root, work, tree) = worktree("rm-unpushed");
        commit(&tree, "more");
        commit(&tree, "more again");
        assert_eq!(
            remove_if_clean(&work, &tree, "wt", None),
            Err("kept: 2 unpushed commits".to_owned())
        );
        assert!(tree.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_dirty_or_untracked_file_keeps_the_folder() {
        let (root, work, tree) = worktree("rm-dirty");
        std::fs::write(tree.join(".gitignore"), "ignored\nmore\n").unwrap();
        let why = remove_if_clean(&work, &tree, "wt", None).unwrap_err();
        assert!(why.starts_with("kept: 1 file"), "{why}");
        git(&tree, &["checkout", "--", ".gitignore"]).unwrap();
        std::fs::write(tree.join("new.txt"), "x").unwrap();
        let why = remove_if_clean(&work, &tree, "wt", None).unwrap_err();
        assert!(why.starts_with("kept: 1 file"), "{why}");
        assert!(tree.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    fn kept(work: &Path, tree: &Path) -> String {
        let why = remove_if_clean(work, tree, "wt", None).unwrap_err();
        assert!(tree.exists(), "the folder must stay: {why}");
        why
    }

    #[test]
    fn a_branch_not_on_the_remote_keeps_the_folder() {
        let (root, work, tree) = worktree("rm-nobranch");
        git(&tree, &["push", "-q", "origin", "--delete", "wt"]).unwrap();
        assert_eq!(kept(&work, &tree), "kept: its branch is not on the remote");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_unreachable_remote_keeps_the_folder() {
        let (root, work, tree) = worktree("rm-unreachable");
        let gone = root.join("no-such-remote").to_string_lossy().into_owned();
        git(&tree, &["remote", "set-url", "origin", &gone]).unwrap();
        assert_eq!(kept(&work, &tree), "kept: the remote could not be reached");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_file_hidden_only_by_the_repos_excludes_file_blocks_removal() {
        let (root, work, tree) = worktree("rm-excludes");
        std::fs::write(root.join("hide"), "secret.txt\n").unwrap();
        git(
            &work,
            &[
                "config",
                "core.excludesFile",
                &root.join("hide").to_string_lossy(),
            ],
        )
        .unwrap();
        std::fs::write(tree.join("secret.txt"), "x").unwrap();
        // Git's own view says the tree is clean.
        assert!(git(&tree, &["status", "--porcelain"]).unwrap().is_empty());
        assert!(kept(&work, &tree).starts_with("kept: 1 file"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_stash_entry_keeps_the_folder() {
        let (root, work, tree) = worktree("rm-stash");
        std::fs::write(tree.join(".gitignore"), "ignored\nmore\n").unwrap();
        git(&tree, &["stash"]).unwrap();
        assert_eq!(
            kept(&work, &tree),
            "kept: 1 stash entry saved on its branch"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// Another worktree of the repo, pushed, named `name`.
    fn second_worktree(root: &Path, work: &Path, name: &str) -> PathBuf {
        let tree = root.join(".sugento-worktrees").join(name);
        git(
            work,
            &["worktree", "add", "-q", "-b", name, &tree.to_string_lossy()],
        )
        .unwrap();
        git(&tree, &["push", "-q", "origin", name]).unwrap();
        tree
    }

    #[test]
    fn a_stash_of_another_branch_does_not_keep_the_folder() {
        let (root, work, tree) = worktree("rm-other-stash");
        // An old stash made in the main checkout, and one in a sibling worktree.
        std::fs::write(work.join(".gitignore"), "ignored\nmore\n").unwrap();
        git(&work, &["stash"]).unwrap();
        let sibling = second_worktree(&root, &work, "sibling");
        std::fs::write(sibling.join(".gitignore"), "ignored\nother\n").unwrap();
        git(&sibling, &["stash"]).unwrap();
        // Neither blocks this folder, and the stashes are still there.
        assert_eq!(remove_if_clean(&work, &tree, "wt", None), Ok(()));
        assert!(!tree.exists());
        assert!(git(&work, &["rev-parse", "--verify", "-q", "refs/stash"]).is_ok());
        // The sibling's own stash still keeps the sibling, and only it.
        assert_eq!(
            remove_if_clean(&work, &sibling, "sibling", None),
            Err("kept: 1 stash entry saved on its branch".to_owned())
        );
        assert!(sibling.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_stash_from_a_branch_the_folder_was_on_keeps_it() {
        let (root, work, tree) = worktree("rm-moved-stash");
        git(&tree, &["checkout", "-q", "-b", "side"]).unwrap();
        std::fs::write(tree.join(".gitignore"), "ignored\nmore\n").unwrap();
        git(&tree, &["stash"]).unwrap();
        git(&tree, &["checkout", "-q", "wt"]).unwrap();
        assert_eq!(
            kept(&work, &tree),
            "kept: 1 stash entry saved on its branch"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unpushed_work_is_kept_next_to_an_unrelated_stash() {
        let (root, work, tree) = worktree("rm-stash-unpushed");
        std::fs::write(work.join(".gitignore"), "ignored\nmore\n").unwrap();
        git(&work, &["stash"]).unwrap();
        commit(&tree, "more");
        assert_eq!(kept(&work, &tree), "kept: 1 unpushed commit".to_owned());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Finished workers next to an old stash: the clean one is removed; the
    /// one with unpushed work stays with its work but loses its `target`.
    #[test]
    fn a_kept_folder_loses_its_target_and_a_stash_elsewhere_blocks_nobody() {
        let (root, work, clean) = worktree("rm-tidy-target");
        let ignore = "ignored\ntarget/\n";
        std::fs::write(work.join(".gitignore"), ignore).unwrap();
        commit(&work, "ignore target");
        let stuck = second_worktree(&root, &work, "stuck");
        std::fs::write(clean.join(".gitignore"), ignore).unwrap();
        commit(&clean, "ignore target");
        git(&clean, &["push", "-q", "origin", "wt"]).unwrap();
        for tree in [&clean, &stuck] {
            std::fs::create_dir_all(tree.join("target")).unwrap();
            std::fs::write(tree.join("target").join("big"), vec![0u8; 100]).unwrap();
        }
        std::fs::write(stuck.join("work.txt"), "mine").unwrap();
        commit(&stuck, "mine");
        // An old stash in the main checkout.
        std::fs::write(work.join(".gitignore"), "ignored\ntarget/\nmore\n").unwrap();
        git(&work, &["stash"]).unwrap();
        let tidy = |tree: &Path, branch: &str| crate::Tidy {
            repo: work.clone(),
            worktree: tree.to_owned(),
            branch: branch.to_owned(),
            title: "t".into(),
            why: crate::TidyWhy::Merged,
            pr: None,
            seed_running: false,
            seed_off: false,
            seed_list: vec!["target".into()],
        };
        assert_eq!(
            crate::tidy_now(&tidy(&stuck, "stuck"))
                .map(|why| why.contains("kept: 1 unpushed commit")),
            Some(true)
        );
        assert!(stuck.join("work.txt").exists());
        assert!(
            !stuck.join("target").exists(),
            "build output of a kept folder goes"
        );
        assert_eq!(crate::tidy_now(&tidy(&clean, "wt")), None);
        assert!(!clean.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stash_messages_name_their_branch() {
        assert_eq!(stash_branch("WIP on wt: abc1234 start"), Some("wt"));
        assert_eq!(stash_branch("On wt: my note"), Some("wt"));
        assert_eq!(
            stash_branch("On feature/x: my note: more"),
            Some("feature/x")
        );
        assert_eq!(
            stash_branch("WIP on sugento/card-12/فرع: abc start"),
            Some("sugento/card-12/فرع")
        );
        // Names none we can match: the caller keeps the folder.
        assert_eq!(stash_branch("WIP on (no branch): abc start"), None);
        assert_eq!(stash_branch("made by store"), None);
        assert_eq!(stash_branch("On nowhere"), None);
        assert_eq!(stash_branch("On : empty"), None);
        assert_eq!(stash_branch(""), None);
    }

    #[test]
    fn a_stash_it_cannot_place_keeps_the_folder() {
        // A stash made on a detached HEAD, anywhere in the repo.
        let (root, work, tree) = worktree("rm-detached-stash");
        git(&work, &["checkout", "-q", "--detach"]).unwrap();
        std::fs::write(work.join(".gitignore"), "ignored\nmore\n").unwrap();
        git(&work, &["stash"]).unwrap();
        assert_eq!(
            kept(&work, &tree),
            "kept: 1 stash entry saved on its branch"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_stash_of_its_branch_before_a_rename_keeps_the_folder() {
        let (root, work, tree) = worktree("rm-renamed-stash");
        git(&tree, &["checkout", "-q", "-b", "old"]).unwrap();
        std::fs::write(tree.join(".gitignore"), "ignored\nmore\n").unwrap();
        git(&tree, &["stash"]).unwrap();
        git(&tree, &["branch", "-m", "old", "new"]).unwrap();
        git(&tree, &["checkout", "-q", "wt"]).unwrap();
        assert_eq!(
            kept(&work, &tree),
            "kept: 1 stash entry saved on its branch"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn without_a_head_reflog_a_stash_keeps_the_folder() {
        let (root, work, tree) = worktree("rm-no-reflog");
        std::fs::write(work.join(".gitignore"), "ignored\nmore\n").unwrap();
        git(&work, &["stash"]).unwrap();
        let dir = git(&tree, &["rev-parse", "--absolute-git-dir"]).unwrap();
        std::fs::remove_file(PathBuf::from(dir.trim()).join("logs").join("HEAD")).unwrap();
        assert_eq!(kept(&work, &tree), "kept: could not be checked");
        assert!(tree.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_unfinished_merge_rebase_or_cherry_pick_keeps_the_folder() {
        for (marker, why) in [
            ("MERGE_HEAD", "a merge is not finished"),
            ("CHERRY_PICK_HEAD", "a cherry-pick is not finished"),
            ("rebase-merge", "a rebase is not finished"),
        ] {
            let (root, work, tree) = worktree(&format!("rm-op-{marker}"));
            let dir = git(&tree, &["rev-parse", "--absolute-git-dir"]).unwrap();
            let marker = PathBuf::from(dir.trim()).join(marker);
            if marker.ends_with("rebase-merge") {
                std::fs::create_dir(&marker).unwrap();
            } else {
                std::fs::write(&marker, "0000\n").unwrap();
            }
            assert_eq!(kept(&work, &tree), format!("kept: {why}"));
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn a_squash_merged_branch_is_removed_only_when_the_pull_request_has_its_head() {
        let (root, work, tree) = worktree("rm-merged");
        git(&tree, &["push", "-q", "origin", "--delete", "wt"]).unwrap();
        // Gone from the remote, and no pull request given: kept.
        assert_eq!(kept(&work, &tree), "kept: its branch is not on the remote");
        // A pull request that does not hold HEAD changes nothing.
        assert!(remove_if_clean(&work, &tree, "wt", Some(7)).is_err());
        assert!(tree.exists());
        git(&tree, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]).unwrap();
        // Not the number that merged: kept.
        assert!(remove_if_clean(&work, &tree, "wt", Some(8)).is_err());
        assert!(tree.exists());
        // Dirt still blocks, whatever the pull request holds.
        std::fs::write(tree.join("new.txt"), "x").unwrap();
        assert!(remove_if_clean(&work, &tree, "wt", Some(7)).is_err());
        std::fs::remove_file(tree.join("new.txt")).unwrap();
        assert_eq!(remove_if_clean(&work, &tree, "wt", Some(7)), Ok(()));
        assert!(!tree.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_untracked_gitignore_cannot_hide_work() {
        let (root, work, tree) = worktree("rm-hidden");
        std::fs::create_dir(tree.join("notes")).unwrap();
        std::fs::write(tree.join("notes").join(".gitignore"), "*\n").unwrap();
        std::fs::write(tree.join("notes").join("plan.md"), "x").unwrap();
        // Git's own view says the tree is clean.
        assert!(git(&tree, &["status", "--porcelain"]).unwrap().is_empty());
        assert!(kept(&work, &tree).starts_with("kept: 1 file"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_differently_cased_gitignore_cannot_hide_work() {
        let (root, work, tree) = worktree("rm-case");
        std::fs::create_dir(tree.join("n")).unwrap();
        std::fs::write(tree.join("n").join(".GITIGNORE"), "*\n").unwrap();
        std::fs::write(tree.join("n").join("secret"), "x").unwrap();
        let why = remove_if_clean(&work, &tree, "wt", None).unwrap_err();
        assert!(why.starts_with("kept: "), "{why}");
        assert!(tree.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn tools_own_gitignore_in_an_ignored_folder_does_not_block() {
        let (root, work, tree) = worktree("rm-pytest");
        std::fs::write(tree.join(".gitignore"), "ignored\n.pytest_cache/\n").unwrap();
        commit(&tree, "ignore the cache");
        git(&tree, &["push", "-q", "origin", "wt"]).unwrap();
        std::fs::create_dir(tree.join(".pytest_cache")).unwrap();
        std::fs::write(tree.join(".pytest_cache").join(".gitignore"), "*\n").unwrap();
        std::fs::write(tree.join(".pytest_cache").join("README.md"), "x").unwrap();
        assert_eq!(remove_if_clean(&work, &tree, "wt", None), Ok(()));
        assert!(!tree.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_sibling_folder_and_a_link_are_never_removed() {
        let (root, work, tree) = worktree("rm-sibling");
        let sibling = root.join("sibling");
        std::fs::create_dir(&sibling).unwrap();
        assert!(remove_if_clean(&work, &sibling, "wt", None).is_err());
        assert!(sibling.exists());
        // A folder directly in the worktrees folder that is not a worktree.
        let plain = root.join(".sugento-worktrees").join("plain");
        std::fs::create_dir(&plain).unwrap();
        assert!(remove_if_clean(&work, &plain, "wt", None).is_err());
        assert!(plain.exists());
        #[cfg(unix)]
        {
            let link = root.join(".sugento-worktrees").join("link");
            std::os::unix::fs::symlink(&sibling, &link).unwrap();
            assert!(remove_if_clean(&work, &link, "wt", None).is_err());
            assert!(sibling.exists());
        }
        #[cfg(windows)]
        {
            // A junction needs no special right, unlike a symbolic link.
            let link = root.join(".sugento-worktrees").join("junction");
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&sibling)
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
            assert!(remove_if_clean(&work, &link, "wt", None).is_err());
            assert!(sibling.exists());
        }
        assert!(tree.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_folder_outside_the_worktrees_folder_is_never_removed() {
        let (root, work) = repo("rm-outside");
        assert!(remove_if_clean(&work, &work, "task", None).is_err());
        assert!(work.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    fn commit(work: &Path, what: &str) {
        git(work, &["add", "-A"]).unwrap();
        git(work, &["commit", "-q", "--allow-empty", "-m", what]).unwrap();
    }

    fn pr(number: u64, branch: &str, state: &str) -> PrInfo {
        PrInfo {
            number,
            branch: branch.to_owned(),
            state: state.to_owned(),
            review: String::new(),
            mergeable: String::new(),
            checks_total: 0,
            checks_passed: 0,
            checks_failed: 0,
        }
    }

    #[test]
    fn only_a_clean_and_pushed_folder_has_no_work() {
        let (root, work) = repo("dirty");
        let seen = || look(&work, "task", &[], &[]).0;
        std::fs::write(work.join("ignored"), "x").unwrap();
        assert_eq!(seen(), Work::None);

        std::fs::write(work.join("new"), "x").unwrap();
        assert_eq!(seen(), Work::Unpushed);
        std::fs::remove_file(work.join("new")).unwrap();

        std::fs::write(work.join(".gitignore"), "other\nignored\n").unwrap();
        assert_eq!(seen(), Work::Unpushed);
        commit(&work, "more");
        assert_eq!(seen(), Work::Unpushed);
        git(&work, &["push", "-q", "origin", "task"]).unwrap();
        assert_eq!(seen(), Work::None);

        // A commit on another branch it made counts too.
        git(&work, &["checkout", "-q", "-b", "second"]).unwrap();
        commit(&work, "second");
        git(&work, &["checkout", "-q", "task"]).unwrap();
        assert_eq!(seen(), Work::Unpushed);
        // Unless that branch belongs to another card.
        let others = ["second".to_owned()];
        assert_eq!(look(&work, "task", &others, &[]).0, Work::None);
        let _ = std::fs::remove_dir_all(root);
    }

    fn pointer_for(content: &[u8]) -> String {
        let hash: String = Sha256::digest(content)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{hash}\nsize {}\n",
            content.len()
        )
    }

    #[test]
    fn pulled_lfs_content_is_not_work_but_anything_else_is() {
        let (root, work) = repo("lfs");
        let real = b"the real big file";
        std::fs::write(work.join("big.bin"), pointer_for(real)).unwrap();
        commit(&work, "lfs");
        git(&work, &["push", "-q", "origin", "task"]).unwrap();
        let seen = || look(&work, "task", &[], &[]).0;
        assert_eq!(seen(), Work::None);

        // The agent pulled the real content: shows modified, but no work.
        std::fs::write(work.join("big.bin"), real).unwrap();
        assert_eq!(seen(), Work::None);

        // Same size, other bytes: kept.
        std::fs::write(work.join("big.bin"), b"the real big FILE").unwrap();
        assert_eq!(seen(), Work::Unpushed);
        std::fs::write(work.join("big.bin"), real).unwrap();
        assert_eq!(seen(), Work::None);

        // Any other dirty file keeps it, next to a pulled one.
        std::fs::write(work.join("new"), "x").unwrap();
        assert_eq!(seen(), Work::Unpushed);
        std::fs::remove_file(work.join("new")).unwrap();
        assert_eq!(seen(), Work::None);

        // Staged pulled content is a change in the index: kept.
        git(&work, &["add", "big.bin"]).unwrap();
        assert_eq!(seen(), Work::Unpushed);
        git(&work, &["reset", "-q"]).unwrap();
        assert_eq!(seen(), Work::None);

        // An unpushed commit always blocks.
        std::fs::write(work.join("other"), "y").unwrap();
        commit(&work, "more");
        assert_eq!(seen(), Work::Unpushed);
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn a_mode_change_or_a_link_on_a_pulled_file_is_kept() {
        use std::os::unix::fs::PermissionsExt;
        let (root, work) = repo("lfs-mode");
        let real = b"the real big file";
        std::fs::write(work.join("big.bin"), pointer_for(real)).unwrap();
        commit(&work, "lfs");
        git(&work, &["push", "-q", "origin", "task"]).unwrap();
        let seen = || look(&work, "task", &[], &[]).0;
        std::fs::write(work.join("big.bin"), real).unwrap();
        assert_eq!(seen(), Work::None);
        let file = work.join("big.bin");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(seen(), Work::Unpushed);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(seen(), Work::None);
        std::fs::remove_file(&file).unwrap();
        std::fs::write(work.join("real.bin"), real).unwrap();
        std::os::unix::fs::symlink("real.bin", &file).unwrap();
        git(&work, &["add", "real.bin"]).unwrap();
        assert_eq!(seen(), Work::Unpushed);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_changed_ordinary_file_is_never_read_as_a_pulled_pointer() {
        let (root, work) = repo("lfs-plain");
        std::fs::write(work.join("a.txt"), "one").unwrap();
        commit(&work, "a");
        git(&work, &["push", "-q", "origin", "task"]).unwrap();
        std::fs::write(work.join("a.txt"), "two").unwrap();
        assert_eq!(look(&work, "task", &[], &[]).0, Work::Unpushed);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn only_a_strict_pointer_parses() {
        let good = pointer_for(b"abc");
        assert_eq!(parse_pointer(&good).map(|p| p.1), Some(3));
        assert!(parse_pointer(&good.replace("size 3", "size 3 ")).is_none());
        assert!(parse_pointer(&format!("{good}extra\n")).is_none());
        assert!(parse_pointer(good.trim_end()).is_none());
        assert!(parse_pointer(&good.replace("sha256:", "sha256:A")).is_none());
        assert!(parse_pointer("hello\n").is_none());
    }

    #[test]
    fn a_squash_merged_branch_that_is_gone_on_the_remote_is_pushed() {
        let (root, work) = repo("squash");
        commit(&work, "more");
        git(&work, &["push", "-q", "origin", "task:refs/pull/5/head"]).unwrap();
        git(&work, &["update-ref", "-d", "refs/remotes/origin/task"]).unwrap();
        let merged = [pr(5, "task", "MERGED")];
        assert_eq!(look(&work, "task", &[], &merged).0, Work::None);
        let _ = std::fs::remove_dir_all(root);
    }

    /// The app's real network setup refuses a local-path remote, so the answer
    /// is "unknown" and the work is kept. The control is the test above: with
    /// plain git the same repo is found pushed.
    #[test]
    fn a_local_path_remote_is_refused_in_the_real_setup_and_the_work_is_kept() {
        let (root, work) = repo("refused");
        commit(&work, "more");
        git(&work, &["push", "-q", "origin", "task:refs/pull/5/head"]).unwrap();
        git(&work, &["update-ref", "-d", "refs/remotes/origin/task"]).unwrap();
        let merged = [pr(5, "task", "MERGED")];
        assert_eq!(look(&work, "task", &[], &merged).0, Work::None);
        REAL_SETUP.with(|flag| flag.set(true));
        let kept = look(&work, "task", &[], &merged).0;
        REAL_SETUP.with(|flag| flag.set(false));
        assert_ne!(kept, Work::None, "the local remote was reached");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_second_open_pr_from_its_worktree_is_found() {
        let (root, work) = repo("second");
        git(&work, &["checkout", "-q", "-b", "second"]).unwrap();
        git(&work, &["push", "-q", "origin", "second"]).unwrap();
        git(&work, &["checkout", "-q", "task"]).unwrap();
        let prs = [
            pr(5, "task", "MERGED"),
            pr(6, "second", "OPEN"),
            pr(7, "x", "OPEN"),
        ];
        assert_eq!(look(&work, "task", &[], &prs), (Work::None, Some(6)));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn other_branches_keep_a_worker_whose_first_pr_merged() {
        let (root, work) = repo("merged-more");
        commit(&work, "more");
        // Squash merged, and the branch is gone on the remote.
        git(&work, &["push", "-q", "origin", "task:refs/pull/5/head"]).unwrap();
        git(&work, &["update-ref", "-d", "refs/remotes/origin/task"]).unwrap();
        let merged = [pr(5, "task", "MERGED")];
        let seen = || look(&work, "task", &[], &merged).0;
        assert_eq!(seen(), Work::None);

        // A second branch with a commit of its own.
        git(&work, &["checkout", "-q", "-b", "second"]).unwrap();
        commit(&work, "second");
        git(&work, &["checkout", "-q", "task"]).unwrap();
        assert_eq!(seen(), Work::Unpushed);
        git(&work, &["branch", "-q", "-D", "second"]).unwrap();
        assert_eq!(seen(), Work::None);

        // Uncommitted files while on another branch.
        git(&work, &["checkout", "-q", "-b", "third"]).unwrap();
        std::fs::write(work.join("new"), "x").unwrap();
        assert_eq!(seen(), Work::Unpushed);
        std::fs::remove_file(work.join("new")).unwrap();
        assert_eq!(seen(), Work::None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_branch_that_was_never_checked_out_is_not_missed() {
        let (root, work) = repo("never");
        commit(&work, "set aside");
        git(&work, &["branch", "backup"]).unwrap();
        git(&work, &["reset", "-q", "--hard", "origin/task"]).unwrap();
        assert_eq!(look(&work, "task", &[], &[]).0, Work::Unpushed);
        let others = ["backup".to_owned()];
        assert_eq!(look(&work, "task", &others, &[]).0, Work::None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_branch_of_the_main_checkout_is_the_users() {
        let (root, work) = repo("main");
        commit(&work, "the user's");
        let tree = root.join("tree");
        git(&work, &["worktree", "add", "-q", "-b", "card", "../tree"]).unwrap();
        // Even when the user moves on, their unpushed branch is not the worker's.
        git(&work, &["checkout", "-q", "-b", "elsewhere"]).unwrap();
        git(&tree, &["reset", "-q", "--hard", "origin/task"]).unwrap();
        assert_eq!(look(&tree, "card", &[], &[]).0, Work::None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_git_call_that_hangs_is_given_up() {
        let (root, work) = repo("slow");
        let mut command = crate::safe_git::command(&work);
        command.args(["-c", "alias.slow=!sleep 60", "slow"]);
        // Left to run, the alias would end by itself after 60 s with `Ok`;
        // the "took too long" error is the proof it was given up on. A give-up
        // that still waited for the alias to end cannot return before its
        // 60 s, so the bound holds that apart with no load margin needed.
        let began = Instant::now();
        let given_up = run(command, Duration::from_millis(500));
        assert_eq!(given_up, Err("took too long".to_owned()));
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "waited for the hang"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_folder_git_cannot_read_has_unknown_work() {
        let (root, work) = repo("broken");
        let plain = work.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        for folder in [root.join("nothing"), plain, root.clone()] {
            assert_eq!(look(&folder, "task", &[], &[]).0, Work::Unknown);
        }
        std::fs::write(work.join(".git").join("HEAD"), "broken").unwrap();
        assert_eq!(look(&work, "task", &[], &[]).0, Work::Unknown);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn what_keeps_a_worker_reads_in_plain_words() {
        let none = Facts::default();
        assert_eq!(reason(5, none), None);
        let all = Facts {
            work: Work::Unpushed,
            other_pr: Some(6),
            unread_mail: true,
            fresh_task: true,
            busy: true,
        };
        assert_eq!(reason(5, all).unwrap(), "PR #5 merged; has unpushed work");
        let second = Facts {
            other_pr: Some(6),
            ..none
        };
        assert_eq!(
            reason(5, second).unwrap(),
            "PR #5 merged; still has PR #6 open"
        );
        for facts in [
            Facts {
                work: Work::Unknown,
                ..none
            },
            Facts {
                unread_mail: true,
                ..none
            },
            Facts {
                fresh_task: true,
                ..none
            },
            Facts { busy: true, ..none },
        ] {
            assert!(reason(5, facts).is_some());
        }
        assert!(!fresh_task(0, 0, 1000));
        assert!(fresh_task(900, 950, 1000));
        assert!(fresh_task(500, 400, 1000));
        assert!(!fresh_task(500, 600, 1000));
        // Data from before turn ends were saved.
        assert!(!fresh_task(500, 0, 1000));
    }
}
