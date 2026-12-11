//! Calls to `git` and the GitHub tool `gh`. The board reads pull request
//! facts from here, so cards show what GitHub says, not what agents claim.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::Value;
use tokio::process::Command;

use crate::model::PrInfo;

async fn run(program: &str, dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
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
pub async fn add_worktree(repo: PathBuf, worktree: PathBuf, branch: String) -> Result<(), String> {
    if worktree.exists() {
        return Ok(());
    }
    if let Some(parent) = worktree.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let path = worktree.to_string_lossy().into_owned();
    // Git still lists a folder that was deleted by hand; forget that entry.
    let _ = run("git", &repo, &["worktree", "remove", &path]).await;
    // New branch first; if the branch already exists, check it out instead.
    match run("git", &repo, &["worktree", "add", "-b", &branch, &path]).await {
        Ok(_) => Ok(()),
        Err(first) => run("git", &repo, &["worktree", "add", &path, &branch])
            .await
            .map(|_| ())
            .map_err(|second| format!("{first}\n{second}")),
    }
}

/// The recent pull requests of the repo.
/// Removes a worker's folder once its pull request is merged. Git refuses
/// when the folder still has unsaved work, and then it is simply kept.
pub async fn remove_worktree(repo: PathBuf, worktree: PathBuf) {
    let path = worktree.display().to_string();
    let _ = run("git", &repo, &["worktree", "remove", &path]).await;
}

pub async fn list_prs(repo: PathBuf) -> Result<Vec<PrInfo>, String> {
    let text = run(
        "gh",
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
    run("gh", &repo, &merge_args(&number, head.as_deref()))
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
}

/// What was said on a pull request: every comment and review with text,
/// oldest first, as (who, what).
pub async fn pr_talk(repo: PathBuf, number: u64) -> Result<Vec<(String, String)>, String> {
    let number = number.to_string();
    let out = run(
        "gh",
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
#[derive(Debug, Clone, Default)]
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
}

const ISSUES_QUERY: &str = "query($owner:String!,$name:String!,$after:String){repository(owner:$owner,name:$name){issues(first:100,after:$after,orderBy:{field:CREATED_AT,direction:DESC}){pageInfo{hasNextPage endCursor}nodes{number title state url labels(first:4){nodes{name}}parent{number}subIssuesSummary{total completed}closedByPullRequestsReferences(first:4){nodes{number}}}}}}";

/// The issues of a repo, open and closed, newest first, with their
/// sub-issue progress and linked pull requests. Falls back to a plain list
/// when the richer question fails.
pub async fn list_issues(repo: PathBuf) -> Result<Vec<Issue>, String> {
    let mut all = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..4 {
        let query = format!("query={ISSUES_QUERY}");
        let cursor = after.as_ref().map(|c| format!("after={c}"));
        let mut args = vec![
            "api",
            "graphql",
            "-F",
            "owner={owner}",
            "-F",
            "name={repo}",
            "-f",
            &query,
        ];
        if let Some(cursor) = &cursor {
            args.extend(["-f", cursor.as_str()]);
        }
        let text = match run("gh", &repo, &args).await {
            Ok(text) => text,
            Err(_) if all.is_empty() => return list_issues_plain(repo).await,
            Err(_) => break,
        };
        let value: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
        let issues = &value["data"]["repository"]["issues"];
        let names = |list: &Value, key: &str| -> Vec<Value> {
            list[key]["nodes"].as_array().cloned().unwrap_or_default()
        };
        for item in issues["nodes"].as_array().into_iter().flatten() {
            all.push(Issue {
                number: item["number"].as_u64().unwrap_or_default(),
                title: item["title"].as_str().unwrap_or_default().to_owned(),
                open: item["state"].as_str() == Some("OPEN"),
                labels: names(item, "labels")
                    .iter()
                    .filter_map(|label| label["name"].as_str().map(str::to_owned))
                    .collect(),
                url: item["url"].as_str().unwrap_or_default().to_owned(),
                parent: item["parent"]["number"].as_u64(),
                sub_total: item["subIssuesSummary"]["total"].as_u64().unwrap_or(0) as u32,
                sub_done: item["subIssuesSummary"]["completed"].as_u64().unwrap_or(0) as u32,
                prs: names(item, "closedByPullRequestsReferences")
                    .iter()
                    .filter_map(|pr| pr["number"].as_u64())
                    .collect(),
            });
        }
        if issues["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
            break;
        }
        after = issues["pageInfo"]["endCursor"].as_str().map(str::to_owned);
    }
    Ok(all)
}

/// The newest issues of a repo without sub-issue facts.
async fn list_issues_plain(repo: PathBuf) -> Result<Vec<Issue>, String> {
    let text = run(
        "gh",
        &repo,
        &[
            "issue",
            "list",
            "--state",
            "all",
            "--limit",
            "100",
            "--json",
            "number,title,state,labels,url",
        ],
    )
    .await?;
    let value: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    Ok(value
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
            ..Issue::default()
        })
        .collect())
}
