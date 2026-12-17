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
        "its base `{name}` is {} behind {main} and has {} of its own. Update `{name}` with {main}. The queue checks again every two minutes",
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub issue: u64,
    pub branch: String,
    pub folder: std::path::PathBuf,
}

/// One fetch per ready batch in a repo. Compare every branch to that exact
/// commit, never to a stale or ambiguous local origin/main.
pub fn check(repo: &Path, requests: &[Request], fetch: fn(&Path) -> Option<String>) -> Vec<Base> {
    let Some(target) = fetch(repo) else {
        return vec![Base::Ready(None); requests.len()];
    };
    requests
        .iter()
        .map(|request| compare(repo, request, &target).unwrap_or(Base::Ready(None)))
        .collect()
}

fn compare(repo: &Path, request: &Request, target: &str) -> Option<Base> {
    let local = format!("refs/heads/{}", request.branch);
    let (base, name) = if git(repo, &["rev-parse", "-q", "--verify", &local]).is_ok() {
        (local, request.branch.clone())
    } else {
        let head = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
        ("HEAD".to_owned(), head.trim().to_owned())
    };
    let range = format!("{base}...{target}");
    let counts = git(repo, &["rev-list", "--left-right", "--count", &range]).ok()?;
    let mut numbers = counts.split_whitespace().map(str::parse::<u32>);
    let result = plan(
        &name,
        "origin's default branch",
        numbers.next()?.ok()?,
        numbers.next()?.ok()?,
        target,
    );
    if matches!(result, Base::Ready(Some(_))) && request.folder.exists() {
        let dirty = git(&request.folder, &["status", "--porcelain"]).ok()?;
        if !dirty.is_empty() {
            return Some(Base::Behind(format!(
                "the worker folder for `{name}` has uncommitted changes. Commit or stash them there. The queue checks again every two minutes"
            )));
        }
    }
    Some(result)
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
             Update `dev` with origin/main. The queue checks again every two minutes"
        );
    }

    fn request(repo: &Path, branch: &str) -> Request {
        Request {
            issue: 1,
            branch: branch.into(),
            folder: repo.join("worker"),
        }
    }

    fn checked(repo: &Path, branch: &str) -> Base {
        check(
            repo,
            &[request(repo, branch)],
            crate::safe_git::fetch_fixture,
        )
        .remove(0)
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
            git(
                folder,
                &["config", "remote.origin.url", &remote.to_string_lossy()],
            )
            .unwrap();
            git(
                folder,
                &[
                    "config",
                    "remote.origin.fetch",
                    "+refs/heads/*:refs/remotes/origin/*",
                ],
            )
            .unwrap();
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
        assert_eq!(checked(&work, "task-1"), Base::Ready(None));
        // Work of its own on top of main is fine too.
        commit(&work, "local");
        assert_eq!(checked(&work, "task-1"), Base::Ready(None));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_base_that_is_only_behind_is_moved_up_to_main() {
        let (root, work, other) = repos("behind");
        commit(&other, "newer");
        git(&other, &["push", "-q", "origin", "main"]).unwrap();
        // The check fetches by itself: the newer commit is seen.
        assert_eq!(
            checked(&work, "task-1"),
            Base::Ready(Some(head(&other, "HEAD")))
        );
        let tree = root.join("new-worker");
        let target = head(&other, "HEAD");
        crate::session::tests::runtime()
            .block_on(crate::github::add_worktree(
                work.clone(),
                tree.clone(),
                "task-1".into(),
                Default::default(),
                Some(target.clone()),
            ))
            .unwrap();
        assert_eq!(head(&tree, "HEAD"), target);
        assert_ne!(head(&work, "HEAD"), target);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_saved_worker_folder_only_fast_forwards_when_clean() {
        let (root, work, other) = repos("saved");
        let request = request(&work, "task");
        let rt = crate::session::tests::runtime();
        let setup = |start| {
            rt.block_on(crate::github::add_worktree(
                work.clone(),
                request.folder.clone(),
                request.branch.clone(),
                Default::default(),
                start,
            ))
        };
        let original = head(&work, "HEAD");
        setup(None).unwrap();
        commit(&other, "newer");
        git(&other, &["push", "-q", "origin", "main"]).unwrap();
        let Base::Ready(Some(target)) = checked(&work, "task") else {
            panic!("expected an update");
        };
        // A change made after the check is kept too.
        let file = request.folder.join("unsaved");
        std::fs::write(&file, "mine").unwrap();
        assert!(setup(Some(target.clone())).is_err());
        assert_eq!(head(&request.folder, "HEAD"), original);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
        assert!(matches!(checked(&work, "task"), Base::Behind(_)));
        std::fs::remove_file(file).unwrap();
        setup(Some(target.clone())).unwrap();
        assert_eq!(head(&request.folder, "HEAD"), target);
        assert_eq!(head(&work, "HEAD"), original);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_base_behind_main_with_its_own_work_is_refused() {
        let (root, work, other) = repos("diverged");
        commit(&other, "newer");
        git(&other, &["push", "-q", "origin", "main"]).unwrap();
        commit(&work, "local");
        let Base::Behind(why) = checked(&work, "task-1") else {
            panic!("a diverged base must wait");
        };
        assert!(why.starts_with("its base `main` is 1 commit behind origin's default branch"));
        // An existing branch of that name is the base, not what is checked out.
        git(&work, &["branch", "task-2", "main~1"]).unwrap();
        assert_eq!(
            checked(&work, "task-2"),
            Base::Ready(Some(head(&other, "HEAD")))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn one_fetch_uses_the_remote_default_even_when_local_tracking_is_stale() {
        let (root, work, other) = repos("master");
        git(&other, &["checkout", "-q", "-b", "master"]).unwrap();
        commit(&other, "latest");
        git(&other, &["push", "-q", "origin", "master"]).unwrap();
        git(
            &root.join("remote"),
            &["symbolic-ref", "HEAD", "refs/heads/master"],
        )
        .unwrap();
        git(
            &work,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        )
        .unwrap();
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        use std::sync::atomic::Ordering::Relaxed;
        let results = check(&work, &[request(&work, "a"), request(&work, "b")], |repo| {
            CALLS.fetch_add(1, Relaxed);
            crate::safe_git::fetch_fixture(repo)
        });
        assert_eq!(CALLS.load(Relaxed), 1);
        assert_eq!(results, vec![Base::Ready(Some(head(&other, "HEAD"))); 2]);
        assert!(crate::safe_git::fetch_head(&work).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_failed_fetch_ignores_stale_tracking_refs() {
        let (root, work, other) = repos("offline");
        commit(&other, "newer");
        git(&other, &["push", "-q", "origin", "main"]).unwrap();
        git(&work, &["fetch", "-q", "origin"]).unwrap();
        commit(&work, "local");
        git(&work, &["config", "remote.origin.url", "../missing"]).unwrap();
        assert_eq!(checked(&work, "a"), Base::Ready(None));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_repo_without_a_remote_is_not_held() {
        let (root, work, _) = repos("alone");
        git(&work, &["remote", "remove", "origin"]).unwrap();
        assert_eq!(checked(&work, "task-1"), Base::Ready(None));
        let _ = std::fs::remove_dir_all(root);
    }
}
