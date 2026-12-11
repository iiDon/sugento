//! Test-only start switch, compiled into debug (Sugento-dev) builds only:
//! `sugento --check-worktree <repo>` runs the app's real worktree add and
//! keep check on a repo folder, with no agent, prints the result and exits.
//! It uses a temp data folder, never the real one.

use std::path::PathBuf;

/// Returns the exit code when the switch was given (and has been handled).
/// 0 only when the add and the keep check both worked.
pub fn run(args: &[String]) -> Option<i32> {
    let Some(at) = args.iter().position(|a| a == "--check-worktree") else {
        return None;
    };
    let Some(repo) = args.get(at + 1).map(PathBuf::from) else {
        println!("check-worktree: error: give a repo folder");
        return Some(2);
    };
    let home = std::env::temp_dir().join(format!("sugento-check-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&home);
    // SAFETY: single-threaded start-up, before anything reads it.
    unsafe { std::env::set_var("SUGENTO_HOME", &home) };
    let worktree = home.join("worktree");
    let branch = "sugento-check".to_owned();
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
        let (work, other) = crate::keep::look(&worktree, &branch, &[], &[]);
        println!("check-worktree: keep {work:?} other_pr {other:?}");
        if work == crate::keep::Work::Unknown {
            println!("check-worktree: error: keep check could not tell");
            code = 1;
        }
    }
    // Leave no worktree entry or branch in the repo.
    for args in [
        &["worktree", "remove", "--force", &worktree.to_string_lossy()][..],
        &["worktree", "prune"][..],
        &["branch", "-D", &branch][..],
    ] {
        let _ = crate::safe_git::command(&repo).args(args).output();
    }
    let _ = std::fs::remove_dir_all(&home);
    Some(code)
}
