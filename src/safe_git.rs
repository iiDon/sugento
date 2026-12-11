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

/// The fixed `-c` overrides. Each key exists in `git help config` (git 2.55).
/// Hooks are wanted at no call site (the app only reads, or makes a worktree
/// or a first commit), so hooks are off everywhere.
fn overrides() -> Vec<String> {
    [
        "core.fsmonitor=false",
        // No hooks: a path that does not exist.
        &format!("core.hooksPath={NO_HOOKS}"),
        "core.sshCommand=ssh",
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
    let mut command = Command::new("git");
    command.arg("--no-pager");
    for one in overrides() {
        command.arg("-c").arg(one);
    }
    command
        .current_dir(folder)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_SSH_COMMAND")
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
        let command = command(Path::new("."));
        for one in [
            "core.fsmonitor=false",
            &format!("core.hooksPath={NO_HOOKS}"),
            "core.sshCommand=ssh",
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
            "GIT_SSH_COMMAND",
            "GIT_EXTERNAL_DIFF",
        ] {
            assert_eq!(env(&command, gone), Some(None), "{gone} not removed");
        }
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
                    let start = ["Command::new(", "\"git\"", ")"].concat();
                    let run = ["run(", "\"git\""].concat();
                    if text.contains(&start) || text.contains(&run) {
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
