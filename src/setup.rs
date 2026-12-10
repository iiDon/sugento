//! First-run checks: are the tools Sugento drives installed and signed in,
//! and is a picked folder a GitHub repo? The setup screens show the answers,
//! so problems are found before the first agent turn instead of during it.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolState {
    Checking,
    /// Installed and usable. The text is its version, or who is signed in.
    Ready(String),
    /// Installed, but not signed in.
    SignedOut,
    Missing,
}

impl ToolState {
    pub fn ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }
}

/// One command-line tool Sugento needs or can use.
pub struct Tool {
    /// The command, such as `gh`. Model names start with it too (`codex`).
    pub key: &'static str,
    pub name: &'static str,
    pub why: &'static str,
    /// What to do when it is missing.
    pub install: &'static str,
    /// What to do when it is installed but signed out.
    pub sign_in: &'static str,
    /// Agent tools are optional one by one; one of them is enough.
    pub required: bool,
    pub state: ToolState,
}

pub fn tools() -> Vec<Tool> {
    let tool = |key, name, why, install, sign_in, required| Tool {
        key,
        name,
        why,
        install,
        sign_in,
        required,
        state: ToolState::Checking,
    };
    vec![
        tool(
            "git",
            "Git",
            "Every worker gets its own branch and folder.",
            "Install it from git-scm.com",
            "",
            true,
        ),
        tool(
            "gh",
            "GitHub CLI",
            "Creates issues, opens and merges pull requests.",
            "Install it from cli.github.com",
            "Run: gh auth login",
            true,
        ),
        tool(
            "claude",
            "Claude Code",
            "Runs agents on your Claude subscription.",
            "npm install -g @anthropic-ai/claude-code",
            "Run: claude",
            false,
        ),
        tool(
            "codex",
            "Codex CLI",
            "Runs agents on your ChatGPT subscription.",
            "npm install -g @openai/codex",
            "Run: codex",
            false,
        ),
        tool(
            "gemini",
            "Gemini CLI",
            "Runs agents on your Google account.",
            "npm install -g @google/gemini-cli",
            "Run: gemini",
            false,
        ),
    ]
}

/// True when the tools allow a first project: Git, a signed-in GitHub CLI,
/// and at least one agent tool.
pub fn ready(tools: &[Tool]) -> bool {
    let required = tools.iter().filter(|t| t.required).all(|t| t.state.ready());
    let agent = tools.iter().any(|t| !t.required && t.state.ready());
    required && agent
}

/// Runs a tool and gives back whether it succeeded and what it printed.
/// `None` means it could not be started or took too long.
async fn output(program: &str, args: &[&str]) -> Option<(bool, String)> {
    // On Windows many of these tools are scripts, which need the shell.
    let mut command = if cfg!(windows) {
        let mut shell = Command::new("cmd");
        shell.arg("/C").arg(program);
        shell
    } else {
        Command::new(program)
    };
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let done = tokio::time::timeout(Duration::from_secs(20), command.output())
        .await
        .ok()?
        .ok()?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
    Some((done.status.success(), text))
}

async fn check(key: &'static str) -> (&'static str, ToolState) {
    let Some((true, text)) = output(key, &["--version"]).await else {
        return (key, ToolState::Missing);
    };
    let version: String = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("installed")
        .chars()
        .take(36)
        .collect();
    if key != "gh" {
        return (key, ToolState::Ready(version));
    }
    match output("gh", &["auth", "status"]).await {
        Some((true, text)) => (
            key,
            ToolState::Ready(signed_in_as(&text).unwrap_or(version)),
        ),
        _ => (key, ToolState::SignedOut),
    }
}

/// Finds the account name in what `gh auth status` prints.
fn signed_in_as(text: &str) -> Option<String> {
    let rest = text.split(" account ").nth(1)?;
    let name = rest.split_whitespace().next()?;
    Some(format!("signed in as {name}"))
}

/// Checks every tool at the same time.
pub async fn check_all() -> Vec<(&'static str, ToolState)> {
    let keys = ["git", "gh", "claude", "codex", "gemini"];
    iced::futures::future::join_all(keys.into_iter().map(check)).await
}

/// What a typed or picked repo folder turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoCheck {
    Empty,
    /// There is no such folder.
    Missing,
    NotGit,
    /// A git repo, but no GitHub address was found in it.
    NoGithub,
    /// A GitHub repo; the text is `owner/name`.
    Good(String),
}

pub fn inspect(raw: &str) -> RepoCheck {
    let raw = raw.trim();
    if raw.is_empty() {
        return RepoCheck::Empty;
    }
    let path = Path::new(raw);
    if !path.is_dir() {
        return RepoCheck::Missing;
    }
    let git = path.join(".git");
    if !git.exists() {
        return RepoCheck::NotGit;
    }
    let config = std::fs::read_to_string(git.join("config")).unwrap_or_default();
    match config.lines().find_map(github_name) {
        Some(name) => RepoCheck::Good(name),
        None => RepoCheck::NoGithub,
    }
}

/// Reads `owner/name` out of a git config line such as
/// `url = git@github.com:owner/name.git`.
fn github_name(line: &str) -> Option<String> {
    let line = line.trim();
    if !line.starts_with("url") {
        return None;
    }
    let rest = line.split("github.com").nth(1)?;
    let name = rest
        .trim_start_matches([':', '/'])
        .trim_end_matches('/')
        .trim_end_matches(".git");
    (name.split('/').count() == 2).then(|| name.to_owned())
}

/// Says what stops the repo list from being used, if anything.
pub fn repos_ok(checks: &[RepoCheck]) -> Result<(), String> {
    if checks.contains(&RepoCheck::Missing) {
        return Err("One of the folders does not exist.".to_owned());
    }
    if checks.contains(&RepoCheck::NotGit) {
        return Err("One of the folders is not a git repo.".to_owned());
    }
    if checks.iter().all(|c| *c == RepoCheck::Empty) {
        return Err("Add at least one repo folder.".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_names_are_read_from_both_address_styles() {
        let https = "\turl = https://github.com/acme/web.git";
        let ssh = "    url = git@github.com:acme/api";
        assert_eq!(github_name(https).as_deref(), Some("acme/web"));
        assert_eq!(github_name(ssh).as_deref(), Some("acme/api"));
        assert_eq!(github_name("url = https://gitlab.com/acme/web.git"), None);
        assert_eq!(github_name("fetch = +refs/heads/*"), None);
    }

    #[test]
    fn the_signed_in_account_is_found() {
        let text = "github.com\n  ✓ Logged in to github.com account octo (keyring)\n";
        assert_eq!(signed_in_as(text).as_deref(), Some("signed in as octo"));
        assert_eq!(signed_in_as("not logged in"), None);
    }
}
