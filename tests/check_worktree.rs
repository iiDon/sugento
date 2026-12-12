//! `--check-worktree` (debug builds only) runs the app's real worktree add and
//! keep check on a repo with no agent. Here the repo has a hostile local git
//! config: no marker file may appear. A control shows plain git would make
//! each one. The switch exists in debug builds only, so the whole test does
//! too: in a release build it would start the real app. CI greps the release
//! binary instead.

#![cfg(debug_assertions)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn slash(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

fn executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn marker(root: &Path, name: &str) -> PathBuf {
    root.join(format!("marker-{name}.txt"))
}

/// Writes a script that adds a line to the marker, then passes input through.
/// Returns the command that runs it.
fn script(root: &Path, name: &str) -> String {
    let path = root.join(format!("{name}.sh"));
    let body = format!(
        "#!/bin/sh\necho hit >> '{}'\ncat\n",
        slash(&marker(root, name))
    );
    std::fs::write(&path, body).unwrap();
    executable(&path);
    format!("sh '{}'", slash(&path))
}

const MARKERS: [&str; 3] = ["fsmonitor", "filter", "hook"];

/// A repo whose own config runs a script through fsmonitor, a filter and a hook.
fn hostile_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    std::fs::write(repo.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    git(
        &repo,
        &["config", "core.fsmonitor", &script(root, "fsmonitor")],
    );
    let filter = script(root, "filter");
    git(&repo, &["config", "filter.evil.smudge", &filter]);
    git(&repo, &["config", "filter.evil.clean", &filter]);
    let hook = repo.join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, format!("#!/bin/sh\n{}\n", script(root, "hook"))).unwrap();
    executable(&hook);
    repo
}

fn app(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_sugento"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn hostile_repo_leaves_no_marker() {
    let root = std::env::temp_dir().join(format!("sugento-hostile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let repo = hostile_repo(&root);

    // Control: plain git on this repo runs each hostile mechanism.
    let control = root.join("control");
    git(
        &repo,
        &["worktree", "add", "-q", &slash(&control), "-b", "control"],
    );
    git(&control, &["status"]);
    for name in MARKERS {
        let path = marker(&root, name);
        assert!(path.exists(), "control: plain git did not run {name}");
        std::fs::remove_file(path).unwrap();
    }
    git(&repo, &["worktree", "remove", "--force", &slash(&control)]);
    git(&repo, &["branch", "-D", "control"]);

    // HOME and USERPROFILE stay as they are: faking them leaves the app with no
    // config folder at all, and the data-folder guard then refuses to run.
    // Config and home folders point at an empty folder: the run must leave it
    // empty, which shows the real data folder is never used.
    let fake_home = root.join("fake-home");
    std::fs::create_dir_all(&fake_home).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_sugento"))
        .env("APPDATA", &fake_home)
        .env("XDG_CONFIG_HOME", &fake_home)
        .env_remove("SUGENTO_HOME")
        .args(["--check-worktree", &repo.to_string_lossy()])
        .output()
        .unwrap();
    assert_eq!(
        std::fs::read_dir(&fake_home).unwrap().count(),
        0,
        "the run wrote to the app data folder"
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "exit {:?}: {text}", out.status.code());
    assert!(text.contains("check-worktree: add ok"), "output: {text}");
    assert!(text.contains("check-worktree: keep"), "output: {text}");
    for name in MARKERS {
        assert!(
            !marker(&root, name).exists(),
            "the app ran hostile {name}: {text}"
        );
    }
    // Nothing is left in the repo.
    let list = Command::new("git")
        .current_dir(&repo)
        .args(["worktree", "list"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&list.stdout).lines().count(), 1);
    let branch = Command::new("git")
        .current_dir(&repo)
        .args(["branch", "--list", "sugento-check*"])
        .output()
        .unwrap();
    assert!(branch.stdout.is_empty(), "branch left behind");

    // A missing argument or repo folder is an error, not a success.
    for args in [
        &["--check-worktree"][..],
        &["--check-worktree", "/no/such/repo"][..],
    ] {
        let out = app(args);
        assert!(
            !out.status.success(),
            "should fail: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // A branch of the user's with the run's name: refuse, and leave it alone.
    git(&repo, &["branch", "mine"]);
    let before = Command::new("git")
        .current_dir(&repo)
        .args(["rev-parse", "mine"])
        .output()
        .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_sugento"))
        .env("SUGENTO_CHECK_BRANCH", "mine")
        .args(["--check-worktree", &repo.to_string_lossy()])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let after = Command::new("git")
        .current_dir(&repo)
        .args(["rev-parse", "mine"])
        .output()
        .unwrap();
    assert_eq!(
        before.stdout, after.stdout,
        "the user's branch was changed or deleted"
    );
    let list = Command::new("git")
        .current_dir(&repo)
        .args(["worktree", "list"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&list.stdout).lines().count(), 1);
    let _ = std::fs::remove_dir_all(&root);
}
