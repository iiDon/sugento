//! Calls to `git` and the GitHub tool `gh`. The board reads pull request
//! facts from here, so cards show what GitHub says, not what agents claim.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;

use crate::model::PrInfo;
use crate::plan_cache::Trouble;

pub(crate) async fn run(dir: &Path, args: &[&str]) -> Result<String, String> {
    let dir = dir.to_path_buf();
    let command = crate::safe_git::built(move || crate::safe_git::gh(&dir)).await;
    finish("gh", Command::from(command), args).await
}

/// Like `run`, for `git`: repo config and hooks are switched off.
async fn run_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let dir = dir.to_path_buf();
    let command = crate::safe_git::built(move || crate::safe_git::command(&dir)).await;
    finish("git", Command::from(command), args).await
}

async fn finish(program: &str, mut command: Command, args: &[&str]) -> Result<String, String> {
    command
        .kill_on_drop(true)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = command
        .output()
        .await
        .map_err(|error| format!("Could not start `{program}`: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// Makes a separate folder for one branch, so a worker has its own copy.
///
/// A new folder is then seeded with `seed` (repo-relative build folders, see
/// `seed.rs`). That is bounded by a timeout and never makes this fail.
///
/// `start`: a newer commit of the default branch that the base was only
/// behind (see `base.rs`); the branch starts there.
pub async fn add_worktree(
    repo: PathBuf,
    worktree: PathBuf,
    branch: String,
    seed: crate::seed::Job,
    start: Option<String>,
) -> Result<(), String> {
    if worktree.exists() {
        if let Some(target) = start {
            // A saved folder may contain work or even belong to another repo.
            let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
            let head = run_git(&worktree, &["symbolic-ref", "HEAD"]).await?;
            if head.trim() != format!("refs/heads/{branch}")
                || run_git(&worktree, &common).await? != run_git(&repo, &common).await?
                || !run_git(&worktree, &["rev-parse", "--show-prefix"])
                    .await?
                    .trim()
                    .is_empty()
            {
                return Err("The saved folder belongs to a different branch or repo.".into());
            }
            fast_forward(&worktree, &target).await?;
        }
        return Ok(());
    }
    if let Some(parent) = worktree.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let path = worktree.to_string_lossy().into_owned();
    // Git still lists a folder that was deleted by hand; forget that entry.
    let _ = run_git(&repo, &["worktree", "remove", &path]).await;
    // The folder is made without files first. A config condition such as
    // `includeIf "gitdir:**/worktrees/**"` or `onbranch:` may be false in the
    // main folder and true here, so the files are written only after the
    // helper has read the config from inside the new folder.
    // New branch first; if the branch already exists, check it out instead.
    let mut args = vec!["worktree", "add", "--no-checkout", "-b", &branch, &path];
    args.extend(start.as_deref());
    let existing = if let Err(first) = run_git(&repo, &args).await {
        let args = ["worktree", "add", "--no-checkout", &path, &branch];
        run_git(&repo, &args)
            .await
            .map_err(|second| format!("{first}\n{second}"))?;
        true
    } else {
        false
    };
    // Only populate the newly created empty folder. Never reset an existing
    // branch to the fetched commit: it could have moved during the check.
    if let Err(error) = run_git(&worktree, &["reset", "--hard", "-q"]).await {
        let kept = discard_new_worktree(&repo, &worktree).await;
        return Err(match kept {
            Some(line) => format!("{error}\n{line}"),
            None => error,
        });
    }
    if existing && let Some(target) = start {
        fast_forward(&worktree, &target).await?;
    }
    // The worker starts now; the copy runs on its own, in the background.
    if seed.managed && crate::managed_seed::allowed(&repo) {
        // Maybe time for a new build of main; it never makes the worker wait.
        crate::managed_seed::kick(repo.clone(), Vec::new());
    }
    if !seed.folders.is_empty() {
        let active = crate::seed::register(&worktree);
        tokio::spawn(seed_new_folder(repo, worktree, seed, active));
    }
    Ok(())
}

/// A late edit or a newly diverged branch must survive the update.
async fn fast_forward(worktree: &Path, target: &str) -> Result<(), String> {
    if !run_git(worktree, &["status", "--porcelain"])
        .await?
        .is_empty()
    {
        return Err(
            "The worker folder changed while the task was starting. Its changes were kept.".into(),
        );
    }
    run_git(
        worktree,
        &[
            "merge",
            "--ff-only",
            "--no-autostash",
            "--no-overwrite-ignore",
            target,
        ],
    )
    .await?;
    Ok(())
}

/// Copies the build folders into a folder that was just made, in the
/// background (see `seed.rs`). One log line per folder; a problem here never
/// stops the worker.
async fn seed_new_folder(
    repo: PathBuf,
    worktree: PathBuf,
    seed: crate::seed::Job,
    active: std::sync::Arc<crate::seed::Active>,
) {
    let mut checked = Vec::new();
    for rel in seed.folders {
        if active.is_cancelled() {
            break;
        }
        // `check-ignore` says yes (exit 0) only for a path git ignores.
        let ignored = run_git(&repo, &["check-ignore", "-q", "--", &format!("{rel}/")])
            .await
            .is_ok();
        checked.push((rel, ignored));
    }
    let env = crate::seed::Env::real();
    let managed = (seed.managed && crate::managed_seed::allowed(&repo))
        .then(crate::managed_seed::root)
        .flatten();
    crate::seed::start_with(
        repo,
        worktree,
        checked,
        seed.from_workers,
        managed,
        env,
        active,
    );
}

/// Takes away a worktree this call just made (no files in it yet). When git
/// itself is refused (a repo whose config cannot be read), what is left is
/// cleaned by hand, but only a folder that holds nothing: inside the app's
/// worktrees folder, not a link, and empty apart from git's own `.git` pointer
/// file. Work in a folder always blocks removal. `Some(line)` says what was
/// kept and why; the stale entry git keeps is dropped by the `worktree remove`
/// at the start of the next `add_worktree`.
async fn discard_new_worktree(repo: &Path, worktree: &Path) -> Option<String> {
    let path = worktree.to_string_lossy().into_owned();
    let _ = run_git(repo, &["worktree", "remove", "--force", &path]).await;
    if !worktree.exists() {
        return None;
    }
    let kept = match remove_if_empty(repo, worktree) {
        Ok(()) => return None,
        Err(why) => format!("The new folder {} was kept: {why}.", worktree.display()),
    };
    eprintln!("sugento: {kept}");
    Some(kept)
}

fn remove_if_empty(repo: &Path, worktree: &Path) -> Result<(), String> {
    let root = repo.parent().map(|dir| dir.join(".sugento-worktrees"));
    let inside = match (root.and_then(|r| r.canonicalize().ok()), worktree.parent()) {
        (Some(root), Some(parent)) => parent.canonicalize().is_ok_and(|p| p == root),
        _ => false,
    };
    if !inside {
        return Err("it is not in the worktrees folder".to_owned());
    }
    let meta = std::fs::symlink_metadata(worktree).map_err(|error| error.to_string())?;
    if !meta.is_dir() || meta.file_type().is_symlink() || is_reparse(&meta) {
        return Err("it is a link, not a folder".to_owned());
    }
    let mut pointer = None;
    for entry in std::fs::read_dir(worktree).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let own = entry.file_name() == ".git"
            && entry
                .metadata()
                .is_ok_and(|m| m.is_file() && !is_reparse(&m));
        if !own {
            return Err("it holds files".to_owned());
        }
        pointer = Some(entry.path());
    }
    if let Some(file) = pointer {
        std::fs::remove_file(file).map_err(|error| error.to_string())?;
    }
    // Never `remove_dir_all`: this fails if anything appeared meanwhile.
    std::fs::remove_dir(worktree).map_err(|error| error.to_string())
}

pub(crate) fn is_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// The recent pull requests of the repo.
pub async fn list_prs(repo: PathBuf) -> Result<Vec<PrInfo>, String> {
    // A hung call ends here: the future is dropped and the process killed.
    tokio::time::timeout(Duration::from_secs(60), list_prs_now(repo))
        .await
        .unwrap_or_else(|_| Err("`gh pr list` took too long".to_owned()))
}

async fn list_prs_now(repo: PathBuf) -> Result<Vec<PrInfo>, String> {
    let text = run(
        &repo,
        &[
            "pr",
            "list",
            "--state",
            "all",
            "--limit",
            "60",
            "--json",
            "number,headRefName,state,reviewDecision,mergeable,statusCheckRollup",
        ],
    )
    .await?;
    let value: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    let list = value.as_array().cloned().unwrap_or_default();
    Ok(list.iter().map(read_pr).collect())
}

fn read_pr(value: &Value) -> PrInfo {
    let mut total = 0;
    let mut passed = 0;
    let mut failed = 0;
    for check in value["statusCheckRollup"].as_array().into_iter().flatten() {
        total += 1;
        // A check run has `conclusion`; an older status has `state`.
        let result = check["conclusion"]
            .as_str()
            .filter(|text| !text.is_empty())
            .or_else(|| check["state"].as_str())
            .unwrap_or_default();
        match result {
            "SUCCESS" | "NEUTRAL" | "SKIPPED" => passed += 1,
            "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED"
            | "STARTUP_FAILURE" => failed += 1,
            _ => {}
        }
    }
    PrInfo {
        number: value["number"].as_u64().unwrap_or(0),
        branch: value["headRefName"].as_str().unwrap_or_default().to_owned(),
        state: value["state"].as_str().unwrap_or_default().to_owned(),
        review: value["reviewDecision"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        mergeable: value["mergeable"].as_str().unwrap_or_default().to_owned(),
        checks_total: total,
        checks_passed: passed,
        checks_failed: failed,
    }
}

/// Merges a pull request: from the Merge button, or after the app's own
/// review. `head` is the reviewed commit; GitHub refuses if the branch has
/// moved past it.
pub async fn merge(repo: PathBuf, number: u64, head: Option<String>) -> Result<(), String> {
    let number = number.to_string();
    run(&repo, &merge_args(&number, head.as_deref()))
        .await
        .map(|_| ())
}

fn merge_args<'a>(number: &'a str, head: Option<&'a str>) -> Vec<&'a str> {
    let mut args = vec!["pr", "merge", number, "--squash"];
    if let Some(head) = head {
        args.extend(["--match-head-commit", head]);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;

    fn discard_setup(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("sugento-gh-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (repo, tree) = (
            dir.join("not-a-repo"),
            dir.join(".sugento-worktrees").join("t"),
        );
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&tree).unwrap();
        (dir, repo, tree)
    }

    fn discard(repo: &Path, tree: &Path) -> Option<String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(discard_new_worktree(repo, tree))
    }

    /// Git cannot take the folder away (here: the repo is no repo at all): an
    /// empty folder, with only git's `.git` pointer, is removed by hand.
    #[test]
    fn a_failed_fill_leaves_no_empty_worktree_even_when_git_refuses() {
        let (dir, repo, tree) = discard_setup("empty");
        std::fs::write(tree.join(".git"), "gitdir: nowhere").unwrap();
        assert_eq!(discard(&repo, &tree), None);
        assert!(!tree.exists(), "an empty worktree was left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Work in the folder always blocks removal, and a line says so.
    #[test]
    fn a_worktree_with_files_is_never_deleted_by_the_cleanup() {
        let (dir, repo, tree) = discard_setup("files");
        std::fs::write(tree.join(".git"), "gitdir: nowhere").unwrap();
        std::fs::write(tree.join("work.txt"), "precious").unwrap();
        let line = discard(&repo, &tree).expect("a line about the kept folder");
        assert!(line.contains("kept"), "{line}");
        assert!(tree.join("work.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder outside the app's worktrees folder is left alone, even empty.
    #[test]
    fn a_folder_outside_the_worktrees_folder_is_left_alone() {
        let (dir, repo, _) = discard_setup("outside");
        let other = dir.join("elsewhere");
        std::fs::create_dir_all(&other).unwrap();
        assert!(discard(&repo, &other).is_some());
        assert!(other.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_merge_after_a_review_is_pinned_to_its_commit() {
        assert_eq!(
            merge_args("7", Some("abc")),
            ["pr", "merge", "7", "--squash", "--match-head-commit", "abc"]
        );
        assert_eq!(merge_args("7", None), ["pr", "merge", "7", "--squash"]);
    }

    #[test]
    fn counts_checks_and_places_the_card() {
        let value: Value = serde_json::from_str(
            r#"{"number":7,"headRefName":"fix","state":"OPEN","reviewDecision":"","mergeable":"MERGEABLE",
            "statusCheckRollup":[{"conclusion":"SUCCESS"},{"conclusion":"","status":"IN_PROGRESS"},{"state":"FAILURE"}]}"#,
        )
        .unwrap();
        let pr = read_pr(&value);
        assert_eq!(
            (pr.checks_total, pr.checks_passed, pr.checks_failed),
            (3, 1, 1)
        );
        assert_eq!(pr.placement().0, Kind::NeedsYou);
    }

    #[test]
    fn reads_open_and_closed_issues_from_one_reply() {
        let mut all = Vec::new();
        let next = read_issues(include_str!("testdata/issues-reply.json"), &mut all).unwrap();
        assert_eq!(next, [Some("CURSOR1".to_owned()), None]);
        assert_eq!(all.len(), 3);
        let epic = &all[0];
        assert_eq!((epic.number, epic.open), (12, true));
        assert_eq!((epic.sub_total, epic.sub_done), (2, 1));
        assert_eq!(epic.labels, ["epic", "area:shop"]);
        let child = &all[1];
        assert_eq!(child.parent, Some(12));
        assert_eq!(child.prs, [15]);
        assert!(!all[2].open);
    }

    #[test]
    fn reads_the_release_pull_request_states_and_words() {
        let mut all = Vec::new();
        let text = r#"{"data":{"repository":{"open":{"nodes":[{"number":1,"state":"OPEN",
            "milestone":{"title":"v1"},"closedByPullRequestsReferences":{"nodes":[
            {"number":2,"state":"OPEN","isDraft":true},{"number":3,"state":"MERGED"}]}}]}}}}"#;
        read_issues(text, &mut all).unwrap();
        assert_eq!(all[0].milestone.as_deref(), Some("v1"));
        assert_eq!(all[0].pr_states, ["DRAFT", "MERGED"]);
        let reply = r#"{"body":" Text ","comments":[{"author":{"login":"sam"},"body":"Yes"}]}"#;
        let detail = read_detail(reply).unwrap();
        assert_eq!(detail.body, "Text");
        assert_eq!(detail.comments, [("sam".to_owned(), "Yes".to_owned())]);
    }

    #[test]
    fn a_later_page_may_hold_one_list_only() {
        let mut all = Vec::new();
        let text = r#"{"data":{"repository":{"closed":{"pageInfo":{"hasNextPage":false},"nodes":[{"number":1,"state":"CLOSED"}]}}}}"#;
        assert_eq!(read_issues(text, &mut all).unwrap(), [None, None]);
        assert_eq!(all.len(), 1);
        assert!(read_issues(r#"{"data":{"repository":null}}"#, &mut all).is_err());
    }

    #[test]
    fn a_list_that_was_cut_short_says_so() {
        let more = || Some("CURSOR".to_owned());
        assert_eq!(cut_note(&[None, None]), None);
        assert_eq!(
            cut_note(&[more(), None]).unwrap(),
            "Showing the newest 400 open issues only"
        );
        assert_eq!(
            cut_note(&[more(), more()]).unwrap(),
            "Showing the newest 400 open and 400 closed issues only"
        );
        let plain = |count: usize| {
            let list = vec![r#"{"number":1,"state":"OPEN"}"#; count];
            read_plain(&format!("[{}]", list.join(","))).unwrap()
        };
        assert_eq!(plain(100).partial, None);
        let cut = plain(101);
        assert_eq!(cut.issues.len(), 100);
        assert_eq!(cut.partial.unwrap(), "Showing the newest 100 issues only");
    }
}

/// What was said on a pull request: every comment and review with text,
/// oldest first, as (who, what).
pub async fn pr_talk(repo: PathBuf, number: u64) -> Result<Vec<(String, String)>, String> {
    let number = number.to_string();
    let out = run(
        &repo,
        &["pr", "view", &number, "--json", "comments,reviews"],
    )
    .await?;
    let value: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let mut all: Vec<(String, String, String)> = Vec::new();
    for key in ["comments", "reviews"] {
        for item in value[key].as_array().into_iter().flatten() {
            let body = item["body"].as_str().unwrap_or_default().trim();
            if body.is_empty() {
                continue;
            }
            let when = item["createdAt"]
                .as_str()
                .or(item["submittedAt"].as_str())
                .unwrap_or_default();
            let who = item["author"]["login"].as_str().unwrap_or("someone");
            all.push((when.to_owned(), who.to_owned(), body.to_owned()));
        }
    }
    all.sort();
    Ok(all.into_iter().map(|(_, who, body)| (who, body)).collect())
}

/// One GitHub issue, as the Plan and issues page shows it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub open: bool,
    pub labels: Vec<String>,
    pub url: String,
    /// The issue this one is a sub-issue of.
    pub parent: Option<u64>,
    /// Sub-issues: how many there are, and how many are closed.
    pub sub_total: u32,
    pub sub_done: u32,
    /// Pull requests that close this issue.
    pub prs: Vec<u64>,
    /// The state of each of those, in the same order: OPEN, DRAFT, MERGED
    /// or CLOSED.
    pub pr_states: Vec<String>,
    /// The release it is planned for.
    pub milestone: Option<String>,
}

/// The words of one issue, for the side panel.
#[derive(Debug, Clone, Default)]
pub struct Detail {
    pub body: String,
    /// (who, what), oldest first.
    pub comments: Vec<(String, String)>,
}

pub async fn issue_detail(repo: PathBuf, number: u64) -> Result<Detail, String> {
    let number = number.to_string();
    let args = ["issue", "view", &number, "--json", "body,comments"];
    let out = tokio::time::timeout(ISSUE_WAIT, run(&repo, &args))
        .await
        .unwrap_or_else(|_| Err("GitHub did not answer in time.".to_owned()))?;
    read_detail(&out)
}

fn read_detail(text: &str) -> Result<Detail, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let words = |value: &Value| value.as_str().unwrap_or_default().trim().to_owned();
    let comments = value["comments"].as_array().into_iter().flatten();
    Ok(Detail {
        body: words(&value["body"]),
        comments: comments
            .map(|item| (words(&item["author"]["login"]), words(&item["body"])))
            .collect(),
    })
}

/// One question for both the open and the closed issues. A follow-up page
/// leaves out the list that is already complete.
const ISSUES_QUERY: &str = "query($owner:String!,$name:String!,$withOpen:Boolean!,$withClosed:Boolean!,$openAfter:String,$closedAfter:String){repository(owner:$owner,name:$name){\
open:issues(first:100,after:$openAfter,states:OPEN,orderBy:{field:CREATED_AT,direction:DESC}) @include(if:$withOpen){...page}\
closed:issues(first:100,after:$closedAfter,states:CLOSED,orderBy:{field:CREATED_AT,direction:DESC}) @include(if:$withClosed){...page}}}\
fragment page on IssueConnection{pageInfo{hasNextPage endCursor}nodes{number title state url milestone{title}labels(first:10){nodes{name}}parent{number}subIssuesSummary{total completed}closedByPullRequestsReferences(first:4){nodes{number state isDraft}}}}";

/// At most this many pages of 100 for each of the two lists.
const ISSUE_PAGES: usize = 4;
/// A call that takes longer than this counts as no connection.
const ISSUE_WAIT: Duration = Duration::from_secs(60);

/// Prints a line about speed when `SUGENTO_TIMING` is set.
pub fn timing(line: impl FnOnce() -> String) {
    if std::env::var_os("SUGENTO_TIMING").is_some() {
        eprintln!("plan: {}", line());
    }
}

/// Adds the issues of one reply to `all`, and gives where the open and the
/// closed list go on, if they do.
fn read_issues(text: &str, all: &mut Vec<Issue>) -> Result<[Option<String>; 2], String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let repo = &value["data"]["repository"];
    if !repo.is_object() {
        return Err("GitHub sent no repository.".to_owned());
    }
    let nodes = |list: &Value| list["nodes"].as_array().cloned().unwrap_or_default();
    let mut next = [None, None];
    for (slot, key) in next.iter_mut().zip(["open", "closed"]) {
        let issues = &repo[key];
        for item in nodes(issues) {
            all.push(Issue {
                number: item["number"].as_u64().unwrap_or_default(),
                title: item["title"].as_str().unwrap_or_default().to_owned(),
                open: item["state"].as_str() == Some("OPEN"),
                labels: nodes(&item["labels"])
                    .iter()
                    .filter_map(|label| label["name"].as_str().map(str::to_owned))
                    .collect(),
                url: item["url"].as_str().unwrap_or_default().to_owned(),
                parent: item["parent"]["number"].as_u64(),
                sub_total: item["subIssuesSummary"]["total"].as_u64().unwrap_or(0) as u32,
                sub_done: item["subIssuesSummary"]["completed"].as_u64().unwrap_or(0) as u32,
                prs: nodes(&item["closedByPullRequestsReferences"])
                    .iter()
                    .filter_map(|pr| pr["number"].as_u64())
                    .collect(),
                pr_states: nodes(&item["closedByPullRequestsReferences"])
                    .iter()
                    .filter(|pr| pr["number"].is_u64())
                    .map(|pr| match pr["isDraft"].as_bool() {
                        Some(true) if pr["state"] == "OPEN" => "DRAFT".to_owned(),
                        _ => pr["state"].as_str().unwrap_or_default().to_owned(),
                    })
                    .collect(),
                milestone: item["milestone"]["title"].as_str().map(str::to_owned),
            });
        }
        if issues["pageInfo"]["hasNextPage"].as_bool() == Some(true) {
            *slot = issues["pageInfo"]["endCursor"].as_str().map(str::to_owned);
        }
    }
    Ok(next)
}

/// The most issues the plain fallback lists.
const PLAIN_LIMIT: usize = 100;

/// The issues read from a repo, and what to tell the user if there are more.
#[derive(Debug, Clone)]
pub struct Listed {
    pub issues: Vec<Issue>,
    pub partial: Option<String>,
}

/// Says which lists still had more pages when the paging stopped.
fn cut_note(next: &[Option<String>; 2]) -> Option<String> {
    let most = ISSUE_PAGES * 100;
    let lists = match (&next[0], &next[1]) {
        (None, None) => return None,
        (Some(_), None) => format!("{most} open"),
        (None, Some(_)) => format!("{most} closed"),
        (Some(_), Some(_)) => format!("{most} open and {most} closed"),
    };
    Some(format!("Showing the newest {lists} issues only"))
}

/// The issues of a repo, as many as are read.
pub async fn list_issues(repo: PathBuf) -> Result<Vec<Issue>, String> {
    list_all_issues(repo).await.map(|listed| listed.issues)
}

/// The issues of a repo, open and closed, with their sub-issue progress and
/// linked pull requests. Falls back to a plain list when GitHub cannot answer
/// the richer question.
pub async fn list_all_issues(repo: PathBuf) -> Result<Listed, String> {
    let mut all = Vec::new();
    let mut next: [Option<String>; 2] = [None, None];
    for page in 0..ISSUE_PAGES {
        let query = format!("query={ISSUES_QUERY}");
        let with_open = format!("withOpen={}", page == 0 || next[0].is_some());
        let with_closed = format!("withClosed={}", page == 0 || next[1].is_some());
        let open_after = next[0].as_ref().map(|c| format!("openAfter={c}"));
        let closed_after = next[1].as_ref().map(|c| format!("closedAfter={c}"));
        let mut args = vec![
            "api",
            "graphql",
            "-F",
            "owner={owner}",
            "-F",
            "name={repo}",
            "-F",
            &with_open,
            "-F",
            &with_closed,
            "-f",
            &query,
        ];
        for cursor in [&open_after, &closed_after].into_iter().flatten() {
            args.extend(["-f", cursor.as_str()]);
        }
        let started = Instant::now();
        let reply = tokio::time::timeout(ISSUE_WAIT, run(&repo, &args))
            .await
            .unwrap_or_else(|_| Err("GitHub did not answer in time.".to_owned()));
        timing(|| {
            format!(
                "call {} for {} took {:?} (ok: {})",
                page + 1,
                repo.display(),
                started.elapsed(),
                reply.is_ok()
            )
        });
        let text = match reply {
            Ok(text) => text,
            // Asking again in another way would not help with these.
            Err(error) if page > 0 || Trouble::of(&error) != Trouble::Other => return Err(error),
            Err(_) => return list_issues_plain(repo).await,
        };
        next = read_issues(&text, &mut all)?;
        if next.iter().all(Option::is_none) {
            break;
        }
    }
    Ok(Listed {
        issues: all,
        partial: cut_note(&next),
    })
}

/// The newest issues of a repo without sub-issue facts.
async fn list_issues_plain(repo: PathBuf) -> Result<Listed, String> {
    // One more than is shown tells whether there are more.
    let limit = (PLAIN_LIMIT + 1).to_string();
    let text = run(
        &repo,
        &[
            "issue",
            "list",
            "--state",
            "all",
            "--limit",
            &limit,
            "--json",
            "number,title,state,labels,url,milestone",
        ],
    )
    .await?;
    read_plain(&text)
}

fn read_plain(text: &str) -> Result<Listed, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let mut issues: Vec<Issue> = value
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| Issue {
            number: item["number"].as_u64().unwrap_or_default(),
            title: item["title"].as_str().unwrap_or_default().to_owned(),
            open: item["state"].as_str() == Some("OPEN"),
            labels: item["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|label| label["name"].as_str().map(str::to_owned))
                .collect(),
            url: item["url"].as_str().unwrap_or_default().to_owned(),
            milestone: item["milestone"]["title"].as_str().map(str::to_owned),
            ..Issue::default()
        })
        .collect();
    let partial = (issues.len() > PLAIN_LIMIT)
        .then(|| format!("Showing the newest {PLAIN_LIMIT} issues only"));
    issues.truncate(PLAIN_LIMIT);
    Ok(Listed { issues, partial })
}
