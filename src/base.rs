//! Before the queue starts a task, the base its branch starts from is held
//! against the repo's default branch on origin. A base that only lacks newer
//! commits is moved up to them; a base behind it with work of its own makes
//! the task wait, and the queue says why.

use std::path::Path;

use crate::keep::git;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Base {
    /// The task may start. `Some(commit)`: from this newer commit of the
    /// default branch, which the base was behind.
    Ready(Option<String>),
    /// Behind the default branch, with work of its own. Why, in plain words.
    Behind(String),
}

/// What to do with a base named `name` that has `own` commits the default
/// branch `main` lacks, and lacks `behind` of its commits. `main_commit` is
/// where `main` is now.
pub fn plan(name: &str, main: &str, own: u32, behind: u32, main_commit: &str) -> Base {
    if behind == 0 {
        return Base::Ready(None);
    }
    if own == 0 {
        return Base::Ready(Some(main_commit.to_owned()));
    }
    Base::Behind(format!(
        "its base `{name}` is {} behind {main} and has {} of its own. It starts by itself once `{name}` is up to date with {main}",
        commits(behind),
        commits(own)
    ))
}

fn commits(count: u32) -> String {
    match count {
        1 => "1 commit".to_owned(),
        _ => format!("{count} commits"),
    }
}

/// Checks the base of a new worker's `branch` in `repo`: that branch when it
/// is there already, else what the repo has checked out. Runs git and may
/// reach the remote, so not on the UI thread. When something cannot be
/// known (no remote, git fails), the task may start, as before.
pub fn check(repo: &Path, branch: &str) -> Base {
    let Some(main) = default_branch(repo) else {
        return Base::Ready(None);
    };
    if let Some(name) = main.strip_prefix("origin/") {
        // Offline, the default branch as last fetched is used.
        let _ = git(repo, &["fetch", "-q", "origin", name]);
    }
    let local = format!("refs/heads/{branch}");
    let (base, name) = if git(repo, &["rev-parse", "-q", "--verify", &local]).is_ok() {
        (local, branch.to_owned())
    } else {
        let head = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
        (
            "HEAD".to_owned(),
            head.unwrap_or_default().trim().to_owned(),
        )
    };
    let range = format!("{base}...{main}");
    let counts = git(repo, &["rev-list", "--left-right", "--count", &range]);
    let target = git(
        repo,
        &["rev-parse", "-q", "--verify", &format!("{main}^{{commit}}")],
    );
    let (Ok(counts), Ok(target)) = (counts, target) else {
        return Base::Ready(None);
    };
    let mut numbers = counts.split_whitespace().map(str::parse::<u32>);
    let (Some(Ok(own)), Some(Ok(behind))) = (numbers.next(), numbers.next()) else {
        return Base::Ready(None);
    };
    plan(&name, &main, own, behind, target.trim())
}

/// The default branch on origin, as `origin/<name>`.
fn default_branch(repo: &Path) -> Option<String> {
    let head = git(
        repo,
        &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"],
    );
    if let Ok(head) = head
        && !head.trim().is_empty()
    {
        return Some(head.trim().to_owned());
    }
    ["origin/main", "origin/master"]
        .into_iter()
        .find(|name| {
            let full = format!("refs/remotes/{name}");
            git(repo, &["rev-parse", "-q", "--verify", &full]).is_ok()
        })
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn only_a_base_with_its_own_work_waits() {
        assert_eq!(plan("main", "origin/main", 3, 0, "abc"), Base::Ready(None));
        assert_eq!(
            plan("main", "origin/main", 0, 2, "abc"),
            Base::Ready(Some("abc".to_owned()))
        );
        let Base::Behind(why) = plan("dev", "origin/main", 1, 2, "abc") else {
            panic!("a base with its own work must wait");
        };
        assert_eq!(
            why,
            "its base `dev` is 2 commits behind origin/main and has 1 commit of its own. \
             It starts by itself once `dev` is up to date with origin/main"
        );
    }

    /// A bare origin, a clone `work` on `main`, and a second clone `other`
    /// that pushes newer commits to origin.
    fn repos(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("sugento-base-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (remote, work, other) = (root.join("remote"), root.join("work"), root.join("other"));
        for folder in [&remote, &work, &other] {
            std::fs::create_dir_all(folder).unwrap();
        }
        git(&remote, &["init", "--bare", "-q", "-b", "main"]).unwrap();
        for folder in [&work, &other] {
            git(folder, &["init", "-q", "-b", "main"]).unwrap();
            for (key, value) in [("user.name", "t"), ("user.email", "t@example.com")] {
                git(folder, &["config", key, value]).unwrap();
            }
            git(folder, &["remote", "add", "origin", "../remote"]).unwrap();
        }
        commit(&work, "start");
        git(&work, &["push", "-q", "origin", "main"]).unwrap();
        git(&other, &["fetch", "-q", "origin"]).unwrap();
        git(&other, &["reset", "-q", "--hard", "origin/main"]).unwrap();
        (root, work, other)
    }

    fn commit(folder: &Path, what: &str) {
        git(folder, &["commit", "-q", "--allow-empty", "-m", what]).unwrap();
    }

    fn head(folder: &Path, of: &str) -> String {
        git(folder, &["rev-parse", of]).unwrap().trim().to_owned()
    }

    #[test]
    fn an_up_to_date_base_starts_as_it_is() {
        let (root, work, _) = repos("fresh");
        git(&work, &["fetch", "-q", "origin"]).unwrap();
        assert_eq!(check(&work, "task-1"), Base::Ready(None));
        // Work of its own on top of main is fine too.
        commit(&work, "local");
        assert_eq!(check(&work, "task-1"), Base::Ready(None));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_base_that_is_only_behind_is_moved_up_to_main() {
        let (root, work, other) = repos("behind");
        commit(&other, "newer");
        git(&other, &["push", "-q", "origin", "main"]).unwrap();
        // The check fetches by itself: the newer commit is seen.
        assert_eq!(
            check(&work, "task-1"),
            Base::Ready(Some(head(&other, "HEAD")))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_base_behind_main_with_its_own_work_is_refused() {
        let (root, work, other) = repos("diverged");
        commit(&other, "newer");
        git(&other, &["push", "-q", "origin", "main"]).unwrap();
        commit(&work, "local");
        let Base::Behind(why) = check(&work, "task-1") else {
            panic!("a diverged base must wait");
        };
        assert!(why.starts_with("its base `main` is 1 commit behind origin/main"));
        // An existing branch of that name is the base, not what is checked out.
        git(&work, &["branch", "task-2", "main~1"]).unwrap();
        assert_eq!(
            check(&work, "task-2"),
            Base::Ready(Some(head(&other, "HEAD")))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_repo_without_a_remote_is_not_held() {
        let (root, work, _) = repos("alone");
        git(&work, &["remote", "remove", "origin"]).unwrap();
        assert_eq!(check(&work, "task-1"), Base::Ready(None));
        let _ = std::fs::remove_dir_all(root);
    }
}
