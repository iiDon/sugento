//! The orchestrator's `add_repo` action: what it may create, creating it, and
//! telling later whether the new folder is still just as it was made.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::{Deserialize, Serialize};

use crate::model::{AgentId, Project};
use crate::rename;

/// What the orchestrator asked for.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub name: String,
    pub folder: String,
    #[serde(default)]
    pub why: String,
    /// Also make a private GitHub repo. Only ever set to true after the user
    /// approved it, or in Autopilot.
    #[serde(default)]
    pub github: bool,
}

/// A repo this action made, as kept on its chat line for Undo.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Added {
    pub lead: AgentId,
    pub path: PathBuf,
    /// The folder as it was right after `git init` and the first commit.
    pub print: u64,
    #[serde(default)]
    pub undone: bool,
}

/// Kept on a chat entry that belongs to this action.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum RepoLine {
    /// An approval card in `Ask me` mode.
    Asked(Request),
    /// The repo was added.
    Added(Added),
}

/// News from the threads that talk to GitHub, picked up by the app.
pub enum Event {
    /// Whose account new repos would go to; the card waits for it.
    Account {
        /// The project's `key`, not its place in the list.
        project: u64,
        chief: AgentId,
        request: Request,
        account: Result<String, String>,
    },
    /// The new folder and its git repo are made (or not): the number is the
    /// folder's fingerprint.
    Created {
        /// The project's `key`, not its place in the list.
        project: u64,
        chief: AgentId,
        request: Request,
        auto: bool,
        path: std::path::PathBuf,
        result: Result<u64, String>,
    },
    /// The private GitHub repo was made, or not.
    Published {
        /// The project's `key`, not its place in the list.
        project: u64,
        chief: AgentId,
        lead: String,
        /// The GitHub repo's name and the account it was made under.
        name: String,
        account: Option<String>,
        result: Result<(), String>,
    },
}

/// The most GitHub repos Autopilot makes without a click in one app run.
pub const MAX_AUTO_GITHUB: u8 = 3;

/// The buttons of the approval card; the first one creates.
pub const OPTIONS: [&str; 2] = ["Create", "Don't create"];

/// Long enough for any real name.
const MAX_NAME: usize = 60;

/// The longest reason shown on the approval card.
const MAX_WHY: usize = 200;

/// The agent's reason as the user may see it: one line, no control
/// characters, not long.
pub fn tidy_why(raw: &str) -> String {
    let one_line = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>();
    let one_line = one_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= MAX_WHY {
        return one_line;
    }
    let cut: String = one_line.chars().take(MAX_WHY - 1).collect();
    format!("{}…", cut.trim_end())
}

/// A folder name must be one plain name that every system accepts.
fn folder_name(raw: &str) -> Result<&str, String> {
    let bad = |why: &str| Err(format!("`{raw}` is not a folder name: {why}."));
    if raw.is_empty() || raw.chars().count() > MAX_NAME {
        return bad("give one short name");
    }
    if raw
        .chars()
        .any(|c| c.is_control() || r#"/\:*?"<>|`"#.contains(c))
    {
        return bad("use no path separators or special characters");
    }
    if raw.starts_with('.') || raw.ends_with('.') || raw != raw.trim() {
        return bad("it cannot start with a dot, or end with a dot or space");
    }
    // Windows keeps these for devices, with any extension.
    let stem = raw.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_uppercase();
    let port = ["COM", "LPT"].iter().any(|device| {
        stem.strip_prefix(device)
            .is_some_and(|n| n.len() == 1 && n.chars().all(|c| c.is_ascii_digit()))
    });
    if port || ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str()) {
        return bad("Windows keeps that name for a device");
    }
    Ok(raw)
}

/// Checks a request and says which folder it would create. Nothing is
/// touched. The folder is always new, next to the project's repos, under
/// `home` and outside every git repo.
pub fn plan(project: &Project, request: &Request, home: &Path) -> Result<PathBuf, String> {
    let name = request.name.trim();
    if name.chars().count() > MAX_NAME || name.chars().any(|c| c.is_control() || c == '`') {
        return Err("Give the repo a short name without special characters.".to_owned());
    }
    rename::check(name, project.repos.iter().map(|r| r.name.as_str()))?;
    let address = format!("lead:{}", rename::slug(name));
    if project.resolve(&address).is_some() {
        return Err(format!("There is already an agent `{address}`."));
    }
    let folder = folder_name(&request.folder)?;
    // Next to the first repo, which is also next to the others when they
    // share a folder.
    let parent = project
        .repos
        .first()
        .and_then(|repo| repo.path.parent())
        .filter(|parent| parent.is_absolute() && parent.is_dir())
        .ok_or("There is no folder next to the project's repos to create it in.")?;
    let real = |path: &Path| {
        path.canonicalize()
            .map_err(|error| format!("Cannot read {}: {error}.", path.display()))
    };
    let (inside, home) = (real(parent)?, real(home)?);
    if !inside.starts_with(&home) {
        return Err(format!("{} is outside your home folder.", parent.display()));
    }
    if let Some(repo) = inside.ancestors().find(|dir| dir.join(".git").exists()) {
        return Err(format!(
            "{} is inside the git repo {}.",
            parent.display(),
            repo.display()
        ));
    }
    if request.github {
        github_name(folder)?;
    }
    let path = parent.join(folder);
    // Whatever the name was, the result must be one step below the parent.
    if path.parent() != Some(parent) || path.file_name().and_then(|n| n.to_str()) != Some(folder) {
        return Err(format!(
            "{folder} would not be directly inside {}.",
            parent.display()
        ));
    }
    if path.symlink_metadata().is_ok() {
        return Err(format!("{} already exists.", path.display()));
    }
    Ok(path)
}

/// Runs git in `folder` only, whatever the app itself was started from.
fn git(folder: &Path, args: &[&str]) -> Result<(), String> {
    let done = crate::safe_git::command(folder)
        .args(args)
        .output()
        .map_err(|error| format!("Could not start git: {error}."))?;
    if done.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&done.stderr).trim().to_owned())
    }
}

/// Runs `gh` with these arguments in a folder and gives back what it printed.
/// The app uses the real one; tests give their own, so the real `gh` never
/// runs in them.
pub type Gh = std::sync::Arc<dyn Fn(&Path, &[String]) -> Result<String, String> + Send + Sync>;

/// How long `gh` may take before it is given up on.
const GH_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Runs a command and gives back what it printed. After `wait` the command
/// and everything it started (`gh` starts git for `--push`) is killed, through
/// the same process tree the agents' tools use.
fn run_limited(
    mut command: tokio::process::Command,
    wait: std::time::Duration,
) -> Result<String, String> {
    command
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        let tree = crate::runner::Tree::default();
        let child = tree
            .spawn(&mut command)
            .map_err(|error| format!("Could not start `{}`: {error}.", "gh"))?;
        match tokio::time::timeout(wait, child.wait_with_output()).await {
            Ok(Ok(done)) => {
                // It ended by itself.
                tree.release();
                if done.status.success() {
                    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
                } else {
                    // The message may be on either stream, or on neither.
                    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
                    let (err, out) = (text(&done.stderr), text(&done.stdout));
                    Err(match (err.is_empty(), out.is_empty()) {
                        (false, _) => err,
                        (true, false) => out,
                        (true, true) => format!("`gh` stopped with {}", done.status),
                    })
                }
            }
            Ok(Err(error)) => {
                tree.kill();
                Err(error.to_string())
            }
            Err(_) => {
                tree.kill();
                Err(format!(
                    "`gh` {TIMED_OUT} {} seconds",
                    wait.as_secs().max(1)
                ))
            }
        }
    })
}

/// Whether this error from `gh` is the 30 second stop. GitHub may have made
/// the repo before that.
pub fn timed_out(why: &str) -> bool {
    why.contains(TIMED_OUT)
}

const TIMED_OUT: &str = "took longer than";

/// The real `gh`, stopped after 30 seconds. It is never started again by
/// itself.
pub fn real_gh() -> Gh {
    std::sync::Arc::new(|folder, args| {
        // `gh` starts git for `--push`: it gets the same hardened environment
        // (the user's own credential helpers still work).
        // Only the call that makes the repo may run in a folder that has no
        // recorded GitHub repo.
        let creates =
            args.first().is_some_and(|a| a == "repo") && args.get(1).is_some_and(|a| a == "create");
        let base = if creates {
            crate::safe_git::gh_for_create(folder)
        } else {
            crate::safe_git::gh(folder)
        };
        let mut command = tokio::process::Command::from(base);
        command.args(args);
        run_limited(command, GH_WAIT)
    })
}

/// A GitHub repo name: plain characters, not starting with a dash (`gh` would
/// read that as an option) or a dot, not long.
pub fn github_name(name: &str) -> Result<(), String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    if name.is_empty()
        || name.len() > 100
        || name.starts_with(['-', '.'])
        || !name.chars().all(plain)
    {
        return Err(format!(
            "`{name}` cannot be a GitHub repo name: use up to 100 letters, digits, `-`, `_` or `.`, and do not start with `-` or `.`."
        ));
    }
    Ok(())
}

/// The arguments that make the private GitHub repo, without `--push`: the
/// git that `gh` starts has no network, and the app pushes the first commit
/// itself (`safe_git::push_first_commit`). `--private` is always there, and the
/// name comes after `--`.
pub fn publish_args(name: &str) -> Vec<String> {
    [
        "repo",
        "create",
        "--private",
        "--source",
        ".",
        "--remote",
        "origin",
        "--",
        name,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Makes a private GitHub repo from the folder's repo and pushes the first
/// commit. Never public. The local repo is left as is if this fails.
pub fn publish(gh: &Gh, push: &Push, path: &Path, owner: &str) -> Result<(), String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("The folder has no name.")?;
    github_name(name)?;
    github_name(owner)?;
    gh(path, &publish_args(name))?;
    // The repo exists now; the first commit goes to its fixed address.
    push(path, owner, name)
}

/// Pushes the first commit of `<owner>/<name>` from a folder. The app uses the
/// real one; tests give their own, so nothing is sent from them.
pub type Push = std::sync::Arc<dyn Fn(&Path, &str, &str) -> Result<(), String> + Send + Sync>;

pub fn real_push() -> Push {
    std::sync::Arc::new(crate::safe_git::push_first_commit)
}

/// The GitHub account new repos would go to, from `gh`: the login only.
pub fn account(gh: &Gh, folder: &Path) -> Result<String, String> {
    let args = ["api", "user", "--jq", ".login"].map(str::to_owned);
    let login = gh(folder, &args)?.trim().to_owned();
    github_name(&login).map_err(|_| "gh gave no account name".to_owned())?;
    Ok(login)
}

/// Makes the folder, with `git init` and a first commit of a README that
/// holds the project's name. Gives back the folder's fingerprint. A folder
/// that already exists is never touched.
pub fn create(path: &Path, project: &str) -> Result<u64, String> {
    std::fs::create_dir(path)
        .map_err(|error| format!("Could not create {}: {error}.", path.display()))?;
    let filled = (|| {
        std::fs::write(path.join("README.md"), format!("# {project}\n"))
            .map_err(|error| error.to_string())?;
        git(path, &["init"])?;
        git(path, &["add", "README.md"])?;
        let commit = ["commit", "-m", "First commit"];
        if git(path, &["config", "user.email"]).is_ok() {
            git(path, &commit)?;
        } else {
            let own = [
                "-c",
                "user.name=Sugento",
                "-c",
                "user.email=sugento@localhost",
            ];
            git(path, &[&own[..], &commit[..]].concat())?;
        }
        fingerprint(path).ok_or_else(|| "The new folder cannot be read.".to_owned())
    })();
    if filled.is_err() {
        // Only what was made just now is in it.
        let _ = std::fs::remove_dir_all(path);
    }
    filled
}

/// A folder being made, kept on disk until the app has recorded its repo, so
/// a close in the middle never leaves a folder nobody knows about.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    /// The project's `key`.
    pub project: u64,
    /// The project's name: it is the text of the folder's README.
    pub name: String,
    /// The repo's name, for adopting the folder.
    pub repo: String,
    pub path: PathBuf,
    /// The folder's fingerprint, once the folder and its commit are done.
    #[serde(default)]
    pub print: Option<u64>,
    /// The app run that wrote it: a start only settles earlier runs' records.
    #[serde(default)]
    pub run: u32,
}

static PENDING_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn pending_file(dir: &Path) -> PathBuf {
    dir.join("pending-repos.json")
}

fn read_pending(dir: &Path) -> Vec<Pending> {
    std::fs::read(pending_file(dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_pending(dir: &Path, list: &[Pending]) {
    let file = pending_file(dir);
    if list.is_empty() {
        let _ = std::fs::remove_file(file);
    } else if let Ok(bytes) = serde_json::to_vec(list) {
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(file, bytes);
    }
}

/// Records (or updates) a folder that is being made.
pub fn note_pending(dir: &Path, pending: Pending) {
    let _guard = PENDING_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = read_pending(dir);
    list.retain(|p| p.path != pending.path);
    list.push(pending);
    write_pending(dir, &list);
}

/// Forgets a folder: its repo is recorded, or it was not made.
pub fn clear_pending(dir: &Path, path: &Path) {
    let _guard = PENDING_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = read_pending(dir);
    list.retain(|p| p.path != path);
    write_pending(dir, &list);
}

/// At start: settles the folders an earlier run left half-made. Deletes
/// nothing. A finished folder (its fingerprint still matches) that is a real
/// directory, not a link, directly inside its project's folder is given back
/// to be adopted. Every other folder is left alone, and its record is
/// cleared. `parents` holds each project's key and the folder its repos are
/// in. Runs no program; it reads files, so it is for a background thread.
pub fn recover(dir: &Path, parents: &[(u64, PathBuf)]) -> Vec<Pending> {
    let _guard = PENDING_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Records of this run belong to folders being made right now: they stay.
    let (own, list): (Vec<_>, Vec<_>) = read_pending(dir)
        .into_iter()
        .partition(|p| p.run == std::process::id());
    if list.is_empty() {
        return Vec::new();
    }
    let adopt = list
        .into_iter()
        .filter(|pending| {
            let Some((_, parent)) = parents.iter().find(|(key, _)| *key == pending.project) else {
                return false;
            };
            let plain = std::fs::symlink_metadata(&pending.path)
                .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
            let inside = match (pending.path.canonicalize(), parent.canonicalize()) {
                (Ok(real), Ok(parent)) => real.parent() == Some(parent.as_path()),
                _ => false,
            };
            plain
                && inside
                && pending.print.is_some()
                && fingerprint(&pending.path) == pending.print
        })
        .collect();
    write_pending(dir, &own);
    adopt
}

/// A number made from every name and byte in a folder, `.git` included. None
/// when something cannot be read or is a link.
fn fingerprint(folder: &Path) -> Option<u64> {
    // FNV-1a: it is saved, so it must not change between app versions.
    fn mix(hash: &mut u64, bytes: &[u8]) {
        let length = (bytes.len() as u64).to_le_bytes();
        for byte in length.iter().chain(bytes) {
            *hash = (*hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
        }
    }
    fn walk(folder: &Path, hash: &mut u64) -> Option<()> {
        let mut entries: Vec<_> = std::fs::read_dir(folder)
            .ok()?
            .collect::<Result<_, _>>()
            .ok()?;
        entries.sort_by_key(|entry| entry.file_name());
        mix(hash, &entries.len().to_le_bytes());
        for entry in entries {
            mix(hash, entry.file_name().as_encoded_bytes());
            let kind = entry.file_type().ok()?;
            if kind.is_dir() {
                mix(hash, b"dir");
                walk(&entry.path(), hash)?;
            } else if kind.is_file() {
                mix(hash, b"file");
                mix(hash, &std::fs::read(entry.path()).ok()?);
            } else {
                return None;
            }
        }
        Some(())
    }
    let mut hash = 0xcbf2_9ce4_8422_2325;
    walk(folder, &mut hash)?;
    Some(hash)
}

/// Deletes the folder if it is still exactly as `create` left it. Says
/// whether it is gone.
pub fn remove_if_untouched(added: &Added) -> bool {
    let real_folder = added
        .path
        .symlink_metadata()
        .is_ok_and(|found| found.is_dir());
    real_folder
        && fingerprint(&added.path) == Some(added.print)
        && std::fs::remove_dir_all(&added.path).is_ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A temp folder with the demo project, whose repos are folders in it.
    pub(crate) fn project_in(label: &str) -> (PathBuf, Project) {
        let root = std::env::temp_dir().join(format!("sugento-add-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut project = crate::demo::state().projects.remove(0);
        for repo in &mut project.repos {
            repo.path = root.join(&repo.name);
            std::fs::create_dir_all(repo.path.join(".git")).unwrap();
        }
        (root, project)
    }

    pub(crate) fn request(name: &str) -> Request {
        Request {
            name: name.to_owned(),
            folder: name.to_owned(),
            why: String::new(),
            github: false,
        }
    }

    fn pending(root: &Path, name: &str, print: Option<u64>) -> Pending {
        Pending {
            project: 1,
            name: "Proj".to_owned(),
            repo: name.to_owned(),
            path: root.join(name),
            print,
            run: 0,
        }
    }

    #[test]
    fn a_record_of_this_run_is_not_settled_at_start() {
        let root = std::env::temp_dir().join(format!("sugento-pending3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("data");
        let path = root.join("now");
        std::fs::create_dir_all(&root).unwrap();
        let print = create(&path, "Proj").unwrap();
        let mut record = pending(&root, "now", Some(print));
        record.run = std::process::id();
        note_pending(&dir, record.clone());
        assert!(recover(&dir, &[(1, root.clone())]).is_empty());
        // Still on file, for a start after a close in the middle.
        assert_eq!(read_pending(&dir), vec![record]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_half_made_folder_is_kept_at_start_and_its_record_cleared() {
        let root = std::env::temp_dir().join(format!("sugento-pending-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("data");
        let half = pending(&root, "half", None);
        std::fs::create_dir_all(half.path.join(".git")).unwrap();
        std::fs::write(half.path.join("README.md"), "# Proj\n").unwrap();
        note_pending(&dir, half.clone());
        let parents = [(1, root.clone())];
        assert!(recover(&dir, &parents).is_empty());
        assert!(half.path.join("README.md").exists());
        assert!(!pending_file(&dir).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_finished_folder_is_adopted_only_while_unchanged_and_never_deleted() {
        let root = std::env::temp_dir().join(format!("sugento-pending2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("data");
        let path = root.join("done");
        std::fs::create_dir_all(&root).unwrap();
        let print = create(&path, "Proj").unwrap();
        let record = pending(&root, "done", Some(print));
        let parents = [(1, root.clone())];
        note_pending(&dir, record.clone());
        assert_eq!(recover(&dir, &parents), vec![record.clone()]);
        // Another project's folder is not this one's.
        note_pending(&dir, record.clone());
        assert!(recover(&dir, &[(2, root.clone())]).is_empty());
        // Not directly inside the project's folder.
        note_pending(&dir, record.clone());
        assert!(recover(&dir, &[(1, root.join("data"))]).is_empty());
        // `.git/index` changed (as after `git status`): kept, not adopted.
        std::fs::write(path.join(".git").join("index"), "changed").unwrap();
        note_pending(&dir, record);
        assert!(recover(&dir, &parents).is_empty());
        assert!(path.join("README.md").exists());
        assert!(path.join(".git").join("index").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bad_folder_names_are_refused() {
        let bad = [
            "", ".", "..", "../x", "a/b", r"a\b", "/abs", r"C:\x", "C:", ".git", "a.", "a ", " a",
            "con", "NUL.txt", "com1", "a\nb", "a*", "a`b",
        ];
        for name in bad {
            assert!(folder_name(name).is_err(), "{name:?}");
        }
        for name in ["admin", "My App", "api_v2.0", "console", "متجر"] {
            assert_eq!(folder_name(name), Ok(name));
        }
    }

    #[test]
    fn only_a_new_folder_next_to_the_repos_is_planned() {
        let (root, mut project) = project_in("plan");
        let home = std::env::temp_dir();
        let check = |project: &Project, name: &str| plan(project, &request(name), &home);
        assert_eq!(check(&project, "admin"), Ok(root.join("admin")));

        // A name or a folder that is taken.
        let taken = project.repos[0].name.clone();
        assert!(check(&project, &taken.to_uppercase()).is_err());
        assert!(check(&project, "../out").is_err());
        std::fs::create_dir(root.join("empty")).unwrap();
        assert!(check(&project, "empty").is_err());

        // Outside the home folder.
        let elsewhere = root.join(&taken);
        assert!(plan(&project, &request("admin"), &elsewhere).is_err());

        // Inside another repo.
        std::fs::create_dir(root.join(".git")).unwrap();
        assert!(check(&project, "admin").is_err());
        std::fs::remove_dir(root.join(".git")).unwrap();

        // No repo to be next to.
        project.repos.clear();
        assert!(check(&project, "admin").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_reason_is_one_short_clean_line() {
        assert_eq!(tidy_why("  a\n\tb\x1b[31m c  "), "a b [31m c");
        assert_eq!(tidy_why(""), "");
        let long = "x".repeat(500);
        let cut = tidy_why(&long);
        assert_eq!(cut.chars().count(), MAX_WHY);
        assert!(cut.ends_with('…'));
        assert_eq!(tidy_why(&"y".repeat(MAX_WHY)).chars().count(), MAX_WHY);
    }

    #[test]
    fn a_planned_folder_is_a_direct_child_of_the_parent() {
        let (root, project) = project_in("child");
        let home = std::env::temp_dir();
        for name in ["a", "My App", "api_v2.0"] {
            let path = plan(&project, &request(name), &home).unwrap();
            assert_eq!(path.parent(), Some(root.as_path()));
            assert_eq!(path.file_name().unwrap(), name);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_failing_command_always_gives_a_reason() {
        let shell = |script: &str| {
            let (program, flag) = if cfg!(windows) {
                ("cmd", "/c")
            } else {
                ("sh", "-c")
            };
            let mut c = tokio::process::Command::new(program);
            c.args([flag, script]).current_dir(std::env::temp_dir());
            c
        };
        let wait = std::time::Duration::from_secs(20);
        // On stdout only, then on neither stream.
        let said = run_limited(shell("echo oops& exit 3"), wait).unwrap_err();
        assert!(said.contains("oops") || cfg!(not(windows)), "{said}");
        let on_stdout = if cfg!(windows) {
            "echo oops& exit 3"
        } else {
            "echo oops; exit 3"
        };
        assert_eq!(run_limited(shell(on_stdout), wait).unwrap_err(), "oops");
        let none = run_limited(shell("exit 3"), wait).unwrap_err();
        assert!(none.starts_with("`gh` stopped with"), "{none}");
    }

    #[test]
    fn a_command_that_takes_too_long_is_killed() {
        let mut slow = if cfg!(windows) {
            let mut c = tokio::process::Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        } else {
            let mut c = tokio::process::Command::new("sleep");
            c.arg("30");
            c
        };
        slow.current_dir(std::env::temp_dir());
        // A command left to run would end with `Ok` after its 30 s; the
        // "took longer" error is the proof it was killed, with no clock.
        let result = run_limited(slow, std::time::Duration::from_millis(300));
        assert!(result.unwrap_err().contains("took longer"));
    }

    #[test]
    fn github_names_are_plain_and_never_start_with_a_dash() {
        for bad in [
            "",
            "-x",
            "--help",
            ".x",
            ".",
            "a b",
            "a/b",
            "é",
            &"a".repeat(101),
        ] {
            assert!(github_name(bad).is_err(), "{bad:?}");
        }
        for good in ["admin", "api_v2.0", "My-App", &"a".repeat(100)] {
            assert!(github_name(good).is_ok(), "{good:?}");
        }
        // A folder like that is fine locally, but not with a GitHub repo.
        let (root, project) = project_in("dash");
        let home = std::env::temp_dir();
        assert!(plan(&project, &request("-x"), &home).is_ok());
        let mut with_github = request("-x");
        with_github.github = true;
        assert!(plan(&project, &with_github, &home).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn publishing_is_always_private_and_puts_the_name_after_dashes() {
        let args = publish_args("admin");
        assert!(args.contains(&"--private".to_owned()));
        assert!(!args.iter().any(|a| a == "--public"));
        assert_eq!(args[args.len() - 2..], ["--", "admin"]);
        let gh: Gh = std::sync::Arc::new(|_, _| panic!("gh must not run for a bad name"));
        let push: Push = std::sync::Arc::new(|_, _, _| panic!("no push for a bad name"));
        assert!(publish(&gh, &push, Path::new("-bad"), "octo").is_err());
    }

    fn made(label: &str) -> (PathBuf, Added) {
        let (root, _) = project_in(label);
        let path = root.join("admin");
        let print = create(&path, "Shop").unwrap();
        let added = Added {
            lead: 1,
            path,
            print,
            undone: false,
        };
        (root, added)
    }

    #[test]
    fn a_new_repo_has_one_commit_and_is_removed_while_untouched() {
        let (root, added) = made("clean");
        let readme = std::fs::read_to_string(added.path.join("README.md")).unwrap();
        assert_eq!(readme, "# Shop\n");
        assert!(git(&added.path, &["rev-parse", "--verify", "HEAD"]).is_ok());
        // Creating over it is refused and leaves it alone.
        assert!(create(&added.path, "Other").is_err());
        assert!(remove_if_untouched(&added));
        assert!(!added.path.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_folder_that_changed_is_kept() {
        type Change = fn(&Path);
        let changes: [(&str, Change); 4] = [
            ("file", |p| std::fs::write(p.join("a.txt"), "x").unwrap()),
            ("edit", |p| {
                std::fs::write(p.join("README.md"), "x").unwrap()
            }),
            ("empty-dir", |p| std::fs::create_dir(p.join("src")).unwrap()),
            ("branch", |p| git(p, &["branch", "work"]).unwrap()),
        ];
        for (label, change) in changes {
            let (root, added) = made(label);
            change(&added.path);
            assert!(!remove_if_untouched(&added), "{label}");
            assert!(added.path.join("README.md").exists());
            let _ = std::fs::remove_dir_all(root);
        }
    }
}
