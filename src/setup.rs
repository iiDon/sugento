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
    let stem = Path::new(program)
        .file_stem()
        .and_then(|name| name.to_str());
    let mut command = if stem == Some("git") {
        // Git is not a script, and gets the hardened setup like every git call.
        Command::from(
            crate::safe_git::built(|| crate::safe_git::command(&std::env::temp_dir())).await,
        )
    } else if stem == Some("gh") {
        // `gh` runs git itself, so it gets the same environment.
        Command::from(crate::safe_git::built(|| crate::safe_git::gh(&std::env::temp_dir())).await)
    } else if cfg!(windows) {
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

    /// A folder under the system temp folder. It is deleted when the test ends.
    struct TempFolder(std::path::PathBuf);

    impl TempFolder {
        fn new(label: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "sugento-setup-test-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn text(&self) -> String {
            self.0.to_str().unwrap().to_owned()
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A folder with a `.git/config` file holding the given text.
    fn repo_with_config(label: &str, config: &str) -> TempFolder {
        let folder = TempFolder::new(label);
        let git = folder.0.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        std::fs::write(git.join("config"), config).unwrap();
        folder
    }

    fn tool_in(key: &'static str, required: bool, state: ToolState) -> Tool {
        Tool {
            key,
            name: key,
            why: "",
            install: "",
            sign_in: "",
            required,
            state,
        }
    }

    #[test]
    fn only_the_ready_state_counts_as_ready() {
        assert!(ToolState::Ready("1.0".into()).ready());
        assert!(!ToolState::SignedOut.ready());
        assert!(!ToolState::Missing.ready());
        assert!(!ToolState::Checking.ready());
    }

    #[test]
    fn ready_is_true_with_git_gh_and_one_agent() {
        let tools = vec![
            tool_in("git", true, ToolState::Ready("2.45".into())),
            tool_in("gh", true, ToolState::Ready("signed in as octo".into())),
            tool_in("claude", false, ToolState::Ready("1.0".into())),
            tool_in("codex", false, ToolState::Missing),
            tool_in("gemini", false, ToolState::Missing),
        ];
        assert!(ready(&tools));
    }

    #[test]
    fn ready_is_true_when_only_gemini_is_usable() {
        let tools = vec![
            tool_in("git", true, ToolState::Ready("2.45".into())),
            tool_in("gh", true, ToolState::Ready("signed in as octo".into())),
            tool_in("claude", false, ToolState::Missing),
            tool_in("codex", false, ToolState::SignedOut),
            tool_in("gemini", false, ToolState::Ready("0.3".into())),
        ];
        assert!(ready(&tools));
    }

    #[test]
    fn ready_is_false_when_git_is_missing() {
        let tools = vec![
            tool_in("git", true, ToolState::Missing),
            tool_in("gh", true, ToolState::Ready("signed in as octo".into())),
            tool_in("claude", false, ToolState::Ready("1.0".into())),
        ];
        assert!(!ready(&tools));
    }

    #[test]
    fn ready_is_false_when_gh_is_signed_out() {
        let tools = vec![
            tool_in("git", true, ToolState::Ready("2.45".into())),
            tool_in("gh", true, ToolState::SignedOut),
            tool_in("claude", false, ToolState::Ready("1.0".into())),
        ];
        assert!(!ready(&tools));
    }

    #[test]
    fn ready_is_false_when_no_agent_tool_is_usable() {
        let tools = vec![
            tool_in("git", true, ToolState::Ready("2.45".into())),
            tool_in("gh", true, ToolState::Ready("signed in as octo".into())),
            tool_in("claude", false, ToolState::Missing),
            tool_in("codex", false, ToolState::SignedOut),
            tool_in("gemini", false, ToolState::Checking),
        ];
        assert!(!ready(&tools));
    }

    #[test]
    fn ready_is_false_for_an_empty_list() {
        assert!(!ready(&[]));
    }

    #[test]
    fn ready_is_false_while_everything_is_still_checking() {
        let tools = vec![
            tool_in("git", true, ToolState::Checking),
            tool_in("gh", true, ToolState::Checking),
            tool_in("claude", false, ToolState::Checking),
        ];
        assert!(!ready(&tools));
    }

    #[test]
    fn inspect_treats_blank_text_as_empty() {
        assert_eq!(inspect(""), RepoCheck::Empty);
        assert_eq!(inspect("   "), RepoCheck::Empty);
    }

    #[test]
    fn inspect_reports_a_folder_that_does_not_exist() {
        let parent = TempFolder::new("missing");
        let path = parent.0.join("no-such-folder");
        assert_eq!(inspect(path.to_str().unwrap()), RepoCheck::Missing);
    }

    #[test]
    fn inspect_reports_a_file_as_missing() {
        let folder = TempFolder::new("file");
        let file = folder.0.join("notes.txt");
        std::fs::write(&file, "hello").unwrap();
        assert_eq!(inspect(file.to_str().unwrap()), RepoCheck::Missing);
    }

    #[test]
    fn inspect_reports_a_plain_folder_as_not_git() {
        let folder = TempFolder::new("plain");
        assert_eq!(inspect(&folder.text()), RepoCheck::NotGit);
    }

    #[test]
    fn inspect_reports_a_git_folder_without_config_as_no_github() {
        let folder = TempFolder::new("no-config");
        std::fs::create_dir_all(folder.0.join(".git")).unwrap();
        assert_eq!(inspect(&folder.text()), RepoCheck::NoGithub);
    }

    #[test]
    fn inspect_reports_a_non_github_remote_as_no_github() {
        let folder = repo_with_config(
            "gitlab",
            "[remote \"origin\"]\n\turl = https://gitlab.com/acme/web.git\n",
        );
        assert_eq!(inspect(&folder.text()), RepoCheck::NoGithub);
    }

    #[test]
    fn inspect_reads_the_owner_and_name_of_a_github_repo() {
        let folder = repo_with_config(
            "github",
            "[remote \"origin\"]\n\turl = git@github.com:acme/api.git\n",
        );
        assert_eq!(
            inspect(&folder.text()),
            RepoCheck::Good("acme/api".to_owned())
        );
    }

    #[test]
    fn inspect_ignores_spaces_around_the_path() {
        let folder = repo_with_config(
            "spaces",
            "[remote \"origin\"]\n\turl = https://github.com/acme/web\n",
        );
        let padded = format!("   {}   ", folder.text());
        assert_eq!(inspect(&padded), RepoCheck::Good("acme/web".to_owned()));
    }

    #[test]
    fn repos_ok_passes_when_every_folder_is_fine() {
        let checks = [
            RepoCheck::Good("acme/web".to_owned()),
            RepoCheck::Good("acme/api".to_owned()),
        ];
        assert_eq!(repos_ok(&checks), Ok(()));
    }

    #[test]
    fn repos_ok_passes_when_a_repo_has_no_github_address() {
        // Not a blocker: the folder is still a git repo.
        let checks = [RepoCheck::NoGithub, RepoCheck::Good("acme/api".to_owned())];
        assert_eq!(repos_ok(&checks), Ok(()));
    }

    #[test]
    fn repos_ok_passes_when_blank_rows_are_mixed_in() {
        let checks = [RepoCheck::Empty, RepoCheck::Good("acme/api".to_owned())];
        assert_eq!(repos_ok(&checks), Ok(()));
    }

    #[test]
    fn repos_ok_fails_when_one_folder_is_missing() {
        let checks = [RepoCheck::Good("acme/api".to_owned()), RepoCheck::Missing];
        assert_eq!(
            repos_ok(&checks),
            Err("One of the folders does not exist.".to_owned())
        );
    }

    #[test]
    fn repos_ok_fails_when_one_folder_is_not_git() {
        let checks = [RepoCheck::Good("acme/api".to_owned()), RepoCheck::NotGit];
        assert_eq!(
            repos_ok(&checks),
            Err("One of the folders is not a git repo.".to_owned())
        );
    }

    #[test]
    fn repos_ok_asks_for_a_folder_when_the_list_is_empty() {
        assert_eq!(
            repos_ok(&[]),
            Err("Add at least one repo folder.".to_owned())
        );
    }

    #[test]
    fn repos_ok_asks_for_a_folder_when_every_row_is_blank() {
        let checks = [RepoCheck::Empty, RepoCheck::Empty];
        assert_eq!(
            repos_ok(&checks),
            Err("Add at least one repo folder.".to_owned())
        );
    }

    #[test]
    fn github_name_ignores_blank_lines() {
        assert_eq!(github_name(""), None);
        assert_eq!(github_name("   "), None);
    }

    #[test]
    fn github_name_allows_extra_spaces_around_the_address() {
        let line = "   url   =   git@github.com:acme/api.git   ";
        assert_eq!(github_name(line).as_deref(), Some("acme/api"));
    }

    #[test]
    fn github_name_accepts_an_address_without_dot_git() {
        assert_eq!(
            github_name("url = https://github.com/acme/web").as_deref(),
            Some("acme/web")
        );
    }

    #[test]
    fn github_name_accepts_a_trailing_slash() {
        assert_eq!(
            github_name("url = https://github.com/acme/web/").as_deref(),
            Some("acme/web")
        );
    }

    #[test]
    fn github_name_accepts_the_ssh_url_style() {
        assert_eq!(
            github_name("url = ssh://git@github.com/acme/web.git").as_deref(),
            Some("acme/web")
        );
    }

    #[test]
    fn github_name_needs_an_owner_and_a_name() {
        assert_eq!(github_name("url = https://github.com/acme"), None);
        assert_eq!(github_name("url = https://github.com/acme/web/extra"), None);
    }

    #[test]
    fn github_name_ignores_lines_that_are_not_urls() {
        assert_eq!(github_name("[remote \"origin\"]"), None);
        assert_eq!(github_name("url"), None);
    }

    #[test]
    fn signed_in_as_ignores_blank_text() {
        assert_eq!(signed_in_as(""), None);
    }

    #[test]
    fn signed_in_as_needs_the_word_account() {
        assert_eq!(signed_in_as("Logged in as octo"), None);
    }

    #[test]
    fn signed_in_as_allows_extra_spaces() {
        let text = "  ✓ Logged in to github.com account    octo   (keyring)";
        assert_eq!(signed_in_as(text).as_deref(), Some("signed in as octo"));
    }

    #[test]
    fn signed_in_as_gives_nothing_when_no_name_follows() {
        assert_eq!(signed_in_as("github.com account"), None);
        assert_eq!(signed_in_as("github.com account  "), None);
    }
}
