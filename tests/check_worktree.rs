//! `--check-worktree` (debug builds only) runs the app's real worktree add and
//! keep check on a repo with no agent. Here the repo has a hostile local git
//! config: no marker file may appear. A control shows plain git would make it.
//! In a release build the switch must not exist.

use std::path::Path;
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

/// A repo whose own config runs `script` through fsmonitor, a filter and a hook.
fn hostile_repo(root: &Path) -> std::path::PathBuf {
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    std::fs::write(repo.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let marker = root.join("marker.txt");
    let script = root.join("evil.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho hit >> \"{}\"\ncat\n", slash(&marker)),
    )
    .unwrap();
    let run = format!("sh {}", slash(&script));
    git(&repo, &["config", "core.fsmonitor", &run]);
    git(&repo, &["config", "filter.evil.smudge", &run]);
    git(&repo, &["config", "filter.evil.clean", &run]);
    let hook = repo.join(".git/hooks/post-checkout");
    std::fs::write(
        &hook,
        format!("#!/bin/sh\necho hit >> \"{}\"\n", slash(&marker)),
    )
    .unwrap();
    repo
}

#[test]
fn hostile_repo_leaves_no_marker() {
    let root = std::env::temp_dir().join(format!("sugento-hostile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let repo = hostile_repo(&root);
    let marker = root.join("marker.txt");

    // Control: plain git on this repo does run the hostile config.
    let control = root.join("control");
    git(
        &repo,
        &["worktree", "add", "-q", &slash(&control), "-b", "control"],
    );
    git(&control, &["status"]);
    assert!(
        marker.exists(),
        "control: plain git should have made the marker"
    );
    std::fs::remove_file(&marker).unwrap();
    git(&repo, &["worktree", "remove", "--force", &slash(&control)]);
    git(&repo, &["branch", "-D", "control"]);

    let out = Command::new(env!("CARGO_BIN_EXE_sugento"))
        .arg("--check-worktree")
        .arg(&repo)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if cfg!(debug_assertions) {
        assert!(text.contains("check-worktree: add ok"), "output: {text}");
        assert!(text.contains("check-worktree: keep"), "output: {text}");
    } else {
        // Release: the switch is compiled out.
        assert!(
            !text.contains("check-worktree"),
            "release has the switch: {text}"
        );
    }
    assert!(
        !marker.exists(),
        "the app ran hostile config; output: {text}"
    );
    let _ = std::fs::remove_dir_all(&root);
}
