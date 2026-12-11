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
    let mut command = std::process::Command::new("git");
    // Newer git tidies up in the background after a commit, which would
    // change `.git` while, or after, its fingerprint is taken.
    command
        .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
        .args(args)
        .current_dir(folder)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let done = command
        .output()
        .map_err(|error| format!("Could not start git: {error}."))?;
    if done.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&done.stderr).trim().to_owned())
    }
}

/// Makes a private GitHub repo from the folder's repo and pushes the first
/// commit, with the `gh` tool. Never public. The local repo is left as is if
/// this fails.
pub fn publish(path: &Path) -> Result<(), String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("The folder has no name.")?;
    let mut command = std::process::Command::new("gh");
    command
        .args([
            "repo",
            "create",
            name,
            "--private",
            "--source",
            ".",
            "--remote",
            "origin",
            "--push",
        ])
        .current_dir(path)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let done = command
        .output()
        .map_err(|error| format!("Could not start `gh`: {error}."))?;
    if done.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&done.stderr).trim().to_owned())
    }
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
