//! When a pull request merges: may its worker and folder be removed?
//!
//! `reason` decides and is pure. `look` collects what git knows about the
//! folder. When git cannot say, everything is kept.

use std::path::Path;

use crate::model::PrInfo;

/// A message from the lead this recent may still be what the worker is about
/// to do.
const FRESH: u64 = 300;

/// What a look at the worker's folder found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Work {
    /// Everything in it is on the remote.
    #[default]
    None,
    Unpushed,
    /// Git could not say.
    Unknown,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Facts {
    pub work: Work,
    /// An open pull request from another branch of the worktree.
    pub other_pr: Option<u64>,
    pub unread_mail: bool,
    pub fresh_task: bool,
    pub busy: bool,
}

/// Why the worker stays after pull request `merged`; none to ship it.
pub fn reason(merged: u64, facts: Facts) -> Option<String> {
    let why = match facts.work {
        // Work that exists nowhere else comes before everything.
        Work::Unpushed => "has unpushed work".to_owned(),
        Work::Unknown => "its folder could not be checked".to_owned(),
        Work::None => {
            if let Some(other) = facts.other_pr {
                format!("still has PR #{other} open")
            } else if facts.unread_mail {
                "has unread messages".to_owned()
            } else if facts.fresh_task {
                "its team lead just sent it more".to_owned()
            } else if facts.busy {
                "still working".to_owned()
            } else {
                return None;
            }
        }
    };
    Some(format!("PR #{merged} merged; {why}"))
}

/// Was the lead's last message (`sent`, 0 for none) recent, or sent after the
/// worker's last turn ended (`ended`, 0 for unknown)?
pub fn fresh_task(sent: u64, ended: u64, now: u64) -> bool {
    sent > 0 && (now.saturating_sub(sent) < FRESH || (ended > 0 && sent > ended))
}

fn git(folder: &Path, args: &[&str]) -> Result<String, String> {
    // A call that reaches a remote may not use a local-path remote, so a
    // failure there is "unknown" and the work is kept. The tests use local
    // remotes, so they take the local setup.
    let network = !cfg!(test) && matches!(args.first(), Some(&"ls-remote" | &"fetch" | &"push"));
    let mut command = if network {
        crate::safe_git::network(folder)
    } else {
        crate::safe_git::command(folder)
    };
    let result = command
        .args(args)
        .output()
        .map_err(|error| error.to_string())
        .and_then(|output| {
            if output.status.success() {
                Ok(String::from_utf8_lossy(&output.stdout).into_owned())
            } else {
                Err(String::from_utf8_lossy(&output.stderr).into_owned())
            }
        });
    if network && let Err(error) = &result {
        // Not silent: the work is kept, and this says why.
        eprintln!(
            "sugento: git {} failed in {}, work is kept: {}",
            args.first().unwrap_or(&""),
            folder.display(),
            error.trim()
        );
    }
    result
}

/// Looks at the worker's folder. `others` are the branches of other cards.
/// Returns what it found and an open pull request from another of its
/// branches. This runs git: never call it on the UI thread.
pub fn look(folder: &Path, branch: &str, others: &[String], prs: &[PrInfo]) -> (Work, Option<u64>) {
    let Ok(branches) = branches(folder, branch, others) else {
        return (Work::Unknown, None);
    };
    let other = prs
        .iter()
        .filter(|pr| pr.state == "OPEN" && branches.contains(&pr.branch))
        .map(|pr| pr.number)
        .max();
    let merged: Vec<String> = prs
        .iter()
        .filter(|pr| pr.state == "MERGED" && branches.contains(&pr.branch))
        .map(|pr| format!("refs/pull/{}/head", pr.number))
        .collect();
    let work = match unpushed(folder, &branches, &merged) {
        Ok(false) => Work::None,
        Ok(true) => Work::Unpushed,
        Err(_) => Work::Unknown,
    };
    (work, other)
}

/// The local branches this worktree has been on.
fn branches(folder: &Path, own: &str, others: &[String]) -> Result<Vec<String>, String> {
    // In a plain folder git would answer for a repo further up.
    let top = git(folder, &["rev-parse", "--show-toplevel"])?;
    let same = |path: &Path| path.canonicalize().map_err(|error| error.to_string());
    if same(Path::new(top.trim()))? != same(folder)? {
        return Err("not the top of a worktree".to_owned());
    }
    // The reflog of HEAD is the worktree's own.
    let log = git(folder, &["log", "-g", "--format=%gs", "HEAD"])?;
    let mut been: Vec<&str> = log
        .lines()
        .filter_map(|line| line.strip_prefix("checkout: moving from "))
        .filter_map(|line| line.split_once(" to "))
        .flat_map(|(from, to)| [from, to])
        .collect();
    let head = git(folder, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    been.push(head.trim());
    been.push(own);
    let local = git(
        folder,
        &["for-each-ref", "--format=%(refname)", "refs/heads"],
    )?;
    Ok(local
        .lines()
        .filter_map(|line| line.strip_prefix("refs/heads/"))
        .filter(|name| been.contains(name))
        .filter(|name| *name == own || !others.iter().any(|other| other == name))
        .map(str::to_owned)
        .collect())
}

/// Uncommitted or untracked files, or commits the remote does not have.
fn unpushed(folder: &Path, branches: &[String], merged: &[String]) -> Result<bool, String> {
    let status = [
        "status",
        "--porcelain",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ];
    if !git(folder, &status)?.trim().is_empty() {
        return Ok(true);
    }
    let refs: Vec<String> = branches
        .iter()
        .map(|name| format!("refs/heads/{name}"))
        .collect();
    let ahead = |pushed: &[&str]| -> Result<bool, String> {
        let mut args = vec!["rev-list", "--count", "HEAD"];
        args.extend(refs.iter().map(String::as_str));
        args.extend(["--not", "--remotes"]);
        args.extend(pushed);
        Ok(git(folder, &args)?.trim() != "0")
    };
    if !ahead(&[])? {
        return Ok(false);
    }
    // After a squash merge the branch may be gone on the remote, but GitHub
    // still holds the pull request's commits.
    if merged.is_empty() {
        return Ok(true);
    }
    let mut args = vec!["ls-remote", "origin"];
    args.extend(merged.iter().map(String::as_str));
    let Ok(found) = git(folder, &args) else {
        return Ok(true);
    };
    let heads: Vec<&str> = found
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|id| git(folder, &["cat-file", "-e", &format!("{id}^{{commit}}")]).is_ok())
        .collect();
    ahead(&heads)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A repo with a pushed `task` branch, next to its bare remote.
    pub(crate) fn repo(name: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("sugento-keep-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (remote, work) = (root.join("remote"), root.join("work"));
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        git(&remote, &["init", "--bare", "-q"]).unwrap();
        git(&work, &["init", "-q", "-b", "task"]).unwrap();
        for (key, value) in [("user.name", "t"), ("user.email", "t@example.com")] {
            git(&work, &["config", key, value]).unwrap();
        }
        std::fs::write(work.join(".gitignore"), "ignored\n").unwrap();
        commit(&work, "start");
        git(&work, &["remote", "add", "origin", "../remote"]).unwrap();
        git(&work, &["push", "-q", "origin", "task"]).unwrap();
        (root, work)
    }

    fn commit(work: &Path, what: &str) {
        git(work, &["add", "-A"]).unwrap();
        git(work, &["commit", "-q", "--allow-empty", "-m", what]).unwrap();
    }

    fn pr(number: u64, branch: &str, state: &str) -> PrInfo {
        PrInfo {
            number,
            branch: branch.to_owned(),
            state: state.to_owned(),
            review: String::new(),
            mergeable: String::new(),
            checks_total: 0,
            checks_passed: 0,
            checks_failed: 0,
        }
    }

    #[test]
    fn only_a_clean_and_pushed_folder_has_no_work() {
        let (root, work) = repo("dirty");
        let seen = || look(&work, "task", &[], &[]).0;
        std::fs::write(work.join("ignored"), "x").unwrap();
        assert_eq!(seen(), Work::None);

        std::fs::write(work.join("new"), "x").unwrap();
        assert_eq!(seen(), Work::Unpushed);
        std::fs::remove_file(work.join("new")).unwrap();

        std::fs::write(work.join(".gitignore"), "other\nignored\n").unwrap();
        assert_eq!(seen(), Work::Unpushed);
        commit(&work, "more");
        assert_eq!(seen(), Work::Unpushed);
        git(&work, &["push", "-q", "origin", "task"]).unwrap();
        assert_eq!(seen(), Work::None);

        // A commit on another branch it made counts too.
        git(&work, &["checkout", "-q", "-b", "second"]).unwrap();
        commit(&work, "second");
        git(&work, &["checkout", "-q", "task"]).unwrap();
        assert_eq!(seen(), Work::Unpushed);
        // Unless that branch belongs to another card.
        let others = ["second".to_owned()];
        assert_eq!(look(&work, "task", &others, &[]).0, Work::None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_squash_merged_branch_that_is_gone_on_the_remote_is_pushed() {
        let (root, work) = repo("squash");
        commit(&work, "more");
        git(&work, &["push", "-q", "origin", "task:refs/pull/5/head"]).unwrap();
        git(&work, &["update-ref", "-d", "refs/remotes/origin/task"]).unwrap();
        let merged = [pr(5, "task", "MERGED")];
        assert_eq!(look(&work, "task", &[], &merged).0, Work::None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_second_open_pr_from_its_worktree_is_found() {
        let (root, work) = repo("second");
        git(&work, &["checkout", "-q", "-b", "second"]).unwrap();
        git(&work, &["push", "-q", "origin", "second"]).unwrap();
        git(&work, &["checkout", "-q", "task"]).unwrap();
        let prs = [
            pr(5, "task", "MERGED"),
            pr(6, "second", "OPEN"),
            pr(7, "x", "OPEN"),
        ];
        assert_eq!(look(&work, "task", &[], &prs), (Work::None, Some(6)));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_folder_git_cannot_read_has_unknown_work() {
        let (root, work) = repo("broken");
        let plain = work.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        for folder in [root.join("nothing"), plain, root.clone()] {
            assert_eq!(look(&folder, "task", &[], &[]).0, Work::Unknown);
        }
        std::fs::write(work.join(".git").join("HEAD"), "broken").unwrap();
        assert_eq!(look(&work, "task", &[], &[]).0, Work::Unknown);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn what_keeps_a_worker_reads_in_plain_words() {
        let none = Facts::default();
        assert_eq!(reason(5, none), None);
        let all = Facts {
            work: Work::Unpushed,
            other_pr: Some(6),
            unread_mail: true,
            fresh_task: true,
            busy: true,
        };
        assert_eq!(reason(5, all).unwrap(), "PR #5 merged; has unpushed work");
        let second = Facts {
            other_pr: Some(6),
            ..none
        };
        assert_eq!(
            reason(5, second).unwrap(),
            "PR #5 merged; still has PR #6 open"
        );
        for facts in [
            Facts {
                work: Work::Unknown,
                ..none
            },
            Facts {
                unread_mail: true,
                ..none
            },
            Facts {
                fresh_task: true,
                ..none
            },
            Facts { busy: true, ..none },
        ] {
            assert!(reason(5, facts).is_some());
        }
        assert!(!fresh_task(0, 0, 1000));
        assert!(fresh_task(900, 950, 1000));
        assert!(fresh_task(500, 400, 1000));
        assert!(!fresh_task(500, 600, 1000));
        // Data from before turn ends were saved.
        assert!(!fresh_task(500, 0, 1000));
    }
}
