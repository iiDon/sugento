//! The one place the app starts `git`. A repo (or a folder an agent worked
//! in) can carry its own config and hooks that run programs: `core.fsmonitor`,
//! `core.hooksPath` hooks (post-checkout) and `core.sshCommand` were proven to
//! run during the app's own calls (issue #246). Every call here switches those
//! off. This is only for the app's own git calls; agents run git their own way.

use std::path::Path;
use std::process::{Command, Stdio};

/// A hooks folder that does not exist, so no hook is ever found.
#[cfg(windows)]
const NO_HOOKS: &str = "NUL";
#[cfg(not(windows))]
const NO_HOOKS: &str = "/dev/null";

/// The user's own ssh setup (their global or system config), so custom keys
/// and proxies keep working. A repo's own `core.sshCommand` is never used.
fn user_ssh() -> String {
    static SSH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SSH.get_or_init(|| {
        let mut asked = Command::new("git");
        asked
            .args(["config", "--get", "core.sshCommand"])
            .stdin(Stdio::null());
        // Not `--global`: in a plain call git reads system, then global.
        // Run where no repo config exists.
        asked
            .current_dir(std::env::temp_dir())
            .env("GIT_CEILING_DIRECTORIES", "/");
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut asked, 0x0800_0000);
        asked
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "ssh".to_owned())
    })
    .clone()
}

/// Filter drivers (`filter.<name>.clean/smudge/process`) run programs on
/// `status` and checkout. Git cannot switch them off with one key, so every
/// driver the repo's own config names is replaced by `cat`.
fn repo_filters(folder: &Path) -> Vec<String> {
    let mut asked = Command::new("git");
    asked
        .args([
            "config",
            "--local",
            "--includes",
            "--name-only",
            "--get-regexp",
            r"^filter\.",
        ])
        .current_dir(folder)
        .stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut asked, 0x0800_0000);
    let Ok(out) = asked.output() else {
        return Vec::new();
    };
    filter_overrides(&String::from_utf8_lossy(&out.stdout))
}

/// From the key names (one per line) to `-c` values.
fn filter_overrides(keys: &str) -> Vec<String> {
    let mut names: Vec<&str> = keys
        .lines()
        .filter_map(|key| key.trim().strip_prefix("filter."))
        .filter_map(|rest| rest.rsplit_once('.').map(|(name, _)| name))
        .collect();
    names.sort_unstable();
    names.dedup();
    names
        .iter()
        .flat_map(|name| {
            [
                format!("filter.{name}.clean=cat"),
                format!("filter.{name}.smudge=cat"),
                format!("filter.{name}.process="),
                format!("filter.{name}.required=false"),
            ]
        })
        .collect()
}

/// The fixed `-c` overrides, for the given ssh command. Hooks are wanted at no
/// call site (the app only reads, or makes a worktree or a first commit), so
/// they are off everywhere.
fn overrides(ssh: &str) -> Vec<String> {
    [
        "core.fsmonitor=false",
        // No hooks: a path that does not exist.
        &format!("core.hooksPath={NO_HOOKS}"),
        &format!("core.sshCommand={ssh}"),
        "core.pager=cat",
        "core.editor=:",
        "protocol.file.allow=user",
        "protocol.ext.allow=never",
        "maintenance.auto=false",
        "gc.auto=0",
    ]
    .iter()
    .map(|one| (*one).to_owned())
    .collect()
}

/// A git command that runs in `folder` with repo-controlled programs off.
pub fn command(folder: &Path) -> Command {
    build(folder, &user_ssh(), &repo_filters(folder))
}

fn build(folder: &Path, ssh: &str, filters: &[String]) -> Command {
    let mut command = Command::new("git");
    command.arg("--no-pager");
    for one in overrides(ssh).iter().chain(filters) {
        command.arg("-c").arg(one);
    }
    command
        .current_dir(folder)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env("GIT_PAGER", "cat")
        .env("GIT_EDITOR", ":")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(folder: &Path, args: &[&str]) -> bool {
        command(folder)
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("sugento-safe-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hostile_repo(dir: &Path) -> std::path::PathBuf {
        let marker = dir.join("marker.txt");
        let script = dir.join("mark.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho x >> \"{}\"\n", marker.display()),
        )
        .unwrap();
        let repo = dir.join("repo");
        std::fs::create_dir(&repo).unwrap();
        assert!(run(&repo, &["init", "-q"]));
        assert!(run(&repo, &["config", "user.email", "a@b"]));
        assert!(run(&repo, &["config", "user.name", "n"]));
        std::fs::write(repo.join("f"), "a").unwrap();
        assert!(run(&repo, &["add", "f"]));
        assert!(run(&repo, &["commit", "-q", "-m", "one"]));
        let path = script.to_string_lossy().replace('\\', "/");
        // Written straight to the file so the helper's own -c flags cannot hide it.
        let config = repo.join(".git").join("config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(&format!(
            "[core]\n\tfsmonitor = {path}\n\thooksPath = {}\n",
            dir.join("hooks").to_string_lossy().replace('\\', "/")
        ));
        std::fs::write(&config, text).unwrap();
        let hooks = dir.join("hooks");
        std::fs::create_dir(&hooks).unwrap();
        std::fs::write(hooks.join("post-checkout"), std::fs::read(&script).unwrap()).unwrap();
        repo
    }

    fn has(command: &Command, one: &str) -> bool {
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        args.windows(2)
            .any(|pair| pair[0] == "-c" && pair[1] == one)
    }

    fn env(command: &Command, key: &str) -> Option<Option<String>> {
        command
            .get_envs()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn the_built_command_has_every_override() {
        let command = build(Path::new("."), "ssh -i k", &[]);
        for one in [
            "core.fsmonitor=false",
            &format!("core.hooksPath={NO_HOOKS}"),
            "core.sshCommand=ssh -i k",
            "core.pager=cat",
            "core.editor=:",
            "protocol.file.allow=user",
            "protocol.ext.allow=never",
        ] {
            assert!(has(&command, one), "missing {one}");
        }
        assert!(command.get_args().any(|a| a == "--no-pager"));
        assert_eq!(env(&command, "GIT_TERMINAL_PROMPT"), Some(Some("0".into())));
        assert_eq!(env(&command, "GIT_EDITOR"), Some(Some(":".into())));
        assert_eq!(env(&command, "GIT_PAGER"), Some(Some("cat".into())));
        for gone in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_EXTERNAL_DIFF",
        ] {
            assert_eq!(env(&command, gone), Some(None), "{gone} not removed");
        }
    }

    #[test]
    fn repo_filters_become_cat() {
        let keys = "filter.lfs.clean\nfilter.lfs.smudge\nfilter.x.y.process\ncore.x";
        let got = filter_overrides(keys);
        for want in [
            "filter.lfs.clean=cat",
            "filter.lfs.smudge=cat",
            "filter.lfs.process=",
            "filter.x.y.clean=cat",
        ] {
            assert!(got.iter().any(|one| one == want), "missing {want}");
        }
        assert!(filter_overrides("core.x").is_empty());
    }

    #[test]
    fn a_repo_filter_does_not_run() {
        let dir = scratch("filter");
        let repo = dir.join("repo");
        std::fs::create_dir(&repo).unwrap();
        assert!(run(&repo, &["init", "-q"]));
        let marker = dir.join("marker.txt");
        let script = dir.join("mark.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho x >> \"{}\"\ncat\n", marker.display()),
        )
        .unwrap();
        let path = script.to_string_lossy().replace('\\', "/");
        let config = repo.join(".git").join("config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(&format!(
            "[filter \"evil\"]\n\tclean = sh {path}\n\tsmudge = sh {path}\n"
        ));
        std::fs::write(&config, text).unwrap();
        std::fs::write(repo.join(".gitattributes"), "* filter=evil\n").unwrap();
        std::fs::write(repo.join("f"), "a").unwrap();
        assert!(run(&repo, &["status", "--porcelain"]));
        assert!(run(&repo, &["add", "f"]));
        assert!(!marker.exists(), "a filter ran");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_ext_transport_is_refused() {
        let dir = scratch("ext");
        let marker = dir.join("marker.txt");
        let url = format!(
            "ext::sh -c \"echo x > {}\"",
            marker.to_string_lossy().replace('\\', "/")
        );
        assert!(run(&dir, &["init", "-q"]));
        let _ = command(&dir).args(["ls-remote", &url]).output();
        assert!(!marker.exists(), "ext transport ran");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repo_config_and_hooks_do_not_run() {
        let dir = scratch("hostile");
        let repo = hostile_repo(&dir);
        assert!(run(&repo, &["status", "--porcelain"]));
        let tree = dir.join("wt");
        assert!(run(
            &repo,
            &["worktree", "add", "-b", "feat", &tree.to_string_lossy()]
        ));
        assert!(!dir.join("marker.txt").exists(), "a repo program ran");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_this_file_starts_git() {
        fn walk(dir: &Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs")
                    && path.file_name().is_some_and(|n| n != "safe_git.rs")
                {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let name = path.file_name().unwrap().to_string_lossy();
                    let start = ["Command::new(", "\"git\"", ")"].concat();
                    let run = ["run(", "\"git\""].concat();
                    // Programs started from a variable can hide git; only
                    // these files do it, and they never get git passed in.
                    let by_name = ["github.rs", "setup.rs", "update.rs", "main.rs"];
                    let hidden = text.lines().any(|line| {
                        let line = line.trim();
                        line.contains("Command::new(")
                            && !line.contains("Command::new(\"")
                            && !by_name.contains(&&*name)
                    });
                    if text.contains(&start) || text.contains(&run) || hidden {
                        found.push(path.display().to_string());
                    }
                }
            }
        }
        let mut found = Vec::new();
        walk(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut found,
        );
        assert!(
            found.is_empty(),
            "git started outside safe_git.rs: {found:?}"
        );
    }
}
