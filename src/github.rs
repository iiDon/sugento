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

/// Merges a pull request. Only ever called from the Merge button.
pub async fn merge(repo: PathBuf, number: u64) -> Result<(), String> {
    let number = number.to_string();
    run("gh", &repo, &["pr", "merge", &number, "--squash"])
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Column;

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
        assert_eq!(pr.placement().0, Column::NeedsYou);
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
#[derive(Debug, Clone)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub open: bool,
    pub labels: Vec<String>,
    pub url: String,
}

/// The newest issues of a repo, open and closed.
pub async fn list_issues(repo: PathBuf) -> Result<Vec<Issue>, String> {
    let text = run(
        "gh",
        &repo,
        &[
            "issue",
            "list",
            "--state",
            "all",
            "--limit",
            "60",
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
        })
        .collect())
}
