//! Test-only start switch, compiled into debug (Sugento-dev) builds only:
//! `sugento --check-worktree <repo>` runs the app's real worktree add and
//! keep check on a repo folder, with no agent, prints the result and exits.
//! It uses a temp data folder, never the real one.

use std::path::PathBuf;

/// Every test-only switch is listed here and nowhere else. `run` puts the data
/// folder under the guard before it calls any of them, so a new switch cannot
/// skip it: it must pass its own folder to `store::use_explicit_test_folder`,
/// or `store::folder()` panics.
type Handler = fn(&[String]) -> Option<i32>;

const SWITCHES: &[(&str, Handler)] = &[
    ("--check-worktree", check_worktree),
    ("--guard-probe", guard_probe),
];

/// Returns the exit code when a switch was given (and has been handled).
pub fn run(args: &[String]) -> Option<i32> {
    let (_, handler) = SWITCHES
        .iter()
        .find(|(name, _)| args.iter().any(|a| a == name))?;
    crate::store::enter_test_only_switch();
    handler(args)
}

/// Test helper for the guard: a switch that forgets to pass its own folder and
/// reads the data folder. It must panic, never return a folder.
fn guard_probe(_args: &[String]) -> Option<i32> {
    let _ = crate::store::folder();
    Some(0)
}

/// 0 only when the add and the keep check both worked.
fn check_worktree(args: &[String]) -> Option<i32> {
    let at = args.iter().position(|a| a == "--check-worktree")?;
    let Some(repo) = args.get(at + 1).map(PathBuf::from) else {
        println!("check-worktree: error: give a repo folder");
        return Some(2);
    };
    let home = std::env::temp_dir().join(format!("sugento-check-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&home);
    // The folder is passed in, not read from the environment.
    crate::store::use_explicit_test_folder(&home);
    let worktree = home.join("worktree");
    // A name of its own, so a branch of the user is never touched. The test
    // sets SUGENTO_CHECK_BRANCH to make a clash.
    let branch = std::env::var("SUGENTO_CHECK_BRANCH").unwrap_or_else(|_| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        format!("sugento-check-{}-{nanos}", std::process::id())
    });
    let git = |args: &[&str]| crate::safe_git::command(&repo).args(args).output();
    let exists = |name: &str| {
        git(&["rev-parse", "--verify", "-q", &format!("refs/heads/{name}")])
            .is_ok_and(|out| out.status.success())
    };
    if exists(&branch) {
        println!("check-worktree: error: branch {branch} already exists");
        let _ = std::fs::remove_dir_all(&home);
        return Some(2);
    }
    let added = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|rt| {
            rt.block_on(crate::github::add_worktree(
                repo.clone(),
                worktree.clone(),
                branch.clone(),
            ))
        });
    let mut code = 0;
    match added {
        Ok(()) => println!("check-worktree: add ok"),
        Err(error) => {
            println!(
                "check-worktree: error: add failed: {}",
                error.replace('\n', " ")
            );
            code = 1;
        }
    }
    if code == 0 {
        // No other cards and no pull request list: there is no board and no
        // network here. Everything else is the call the app makes.
        let (work, other) = crate::keep::look(&worktree, &branch, &[], &[]);
        println!("check-worktree: keep {work:?} other_pr {other:?}");
        if work == crate::keep::Work::Unknown {
            println!("check-worktree: error: keep check could not tell");
            code = 1;
        }
    }
    // Leave no worktree entry or branch in the repo. The branch is ours: it
    // did not exist when this run started.
    let mut failed = Vec::new();
    let mut step = |what: &str, args: &[&str]| {
        if !git(args).is_ok_and(|out| out.status.success()) {
            failed.push(what.to_owned());
        }
    };
    if worktree.exists() {
        step(
            "worktree remove",
            &["worktree", "remove", "--force", &worktree.to_string_lossy()],
        );
    }
    step("worktree prune", &["worktree", "prune"]);
    if exists(&branch) {
        step("branch delete", &["branch", "-D", &branch]);
    }
    if std::fs::remove_dir_all(&home).is_err() && home.exists() {
        failed.push("temp folder remove".to_owned());
    }
    if !failed.is_empty() {
        println!(
            "check-worktree: error: cleanup failed: {}",
            failed.join(", ")
        );
        code = 1;
    }
    Some(code)
}
