//! Team leads keep the GitHub tracker tidy: big work is a parent issue with
//! sub-issues (GitHub's own sub-issues), and each issue carries labels for
//! its type, area and priority.
//!
//! The two actions, `sub_issue` and `set_labels`, are checked here first and
//! then carried out with `gh api` in the lead's repo. A missing label is made
//! before it is used, so a lead can name `area:web` the first time.

use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use crate::actions::Action;
use crate::plan_cache::Trouble;

/// The most labels one action may name.
const MAX_LABELS: usize = 10;
/// GitHub's own limit for a label name.
const MAX_LABEL: usize = 50;
/// GitHub's own limit for an issue title.
const MAX_TITLE: usize = 256;
const MAX_BODY: usize = 20_000;
/// The whole job stops after this; GitHub may be slow but never this slow.
const WAIT: Duration = Duration::from_secs(90);

/// One checked request.
#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    /// Put an issue under `parent`: `issue` when it exists already, else a
    /// new one made from `title` and `body`. `labels` go on it too.
    SubIssue {
        parent: u64,
        issue: Option<u64>,
        title: String,
        body: String,
        labels: Vec<String>,
    },
    /// Add `add` to an issue and take `remove` off; other labels stay.
    Labels {
        issue: u64,
        add: Vec<String>,
        remove: Vec<String>,
    },
}

/// What came of a job, for the lead.
#[derive(Clone, Debug, PartialEq)]
pub struct Done {
    pub text: String,
    /// A new issue was made: the lead needs its number, so a turn starts.
    /// Otherwise the line waits for the lead's next turn.
    pub wake: bool,
}

impl Job {
    /// The job of an action, or why it cannot be done. `None` for any other
    /// action.
    pub fn of(action: &Action) -> Option<Result<Self, String>> {
        Some(match action {
            Action::SubIssue {
                parent,
                issue,
                title,
                body,
                labels,
            } => sub_issue(*parent, *issue, title.as_deref(), body, labels),
            Action::SetLabels {
                issue,
                labels,
                remove,
            } => set_labels(*issue, labels, remove),
            _ => return None,
        })
    }
}

fn sub_issue(
    parent: u64,
    issue: Option<u64>,
    title: Option<&str>,
    body: &str,
    labels: &[String],
) -> Result<Job, String> {
    if parent == 0 || issue == Some(0) {
        return Err("Issue numbers start at 1.".into());
    }
    if issue == Some(parent) {
        return Err("An issue cannot be its own sub-issue.".into());
    }
    let title = title.map(str::trim).unwrap_or_default();
    if issue.is_none() && title.is_empty() {
        return Err("Give `issue` (an existing issue) or `title` (for a new one).".into());
    }
    if issue.is_some() && !title.is_empty() {
        return Err("Give `issue` or `title`, not both.".into());
    }
    if title.chars().count() > MAX_TITLE || title.chars().any(char::is_control) {
        return Err(format!(
            "The title must be one line of at most {MAX_TITLE} characters."
        ));
    }
    if body.chars().count() > MAX_BODY {
        return Err(format!("The body must be at most {MAX_BODY} characters."));
    }
    if body.contains('\0') {
        return Err("The body cannot contain a null character.".into());
    }
    Ok(Job::SubIssue {
        parent,
        issue,
        title: title.to_owned(),
        body: body.trim().to_owned(),
        labels: label_names(labels)?,
    })
}

fn set_labels(issue: u64, add: &[String], remove: &[String]) -> Result<Job, String> {
    if issue == 0 {
        return Err("Issue numbers start at 1.".into());
    }
    let (add, remove) = (label_names(add)?, label_names(remove)?);
    if add.is_empty() && remove.is_empty() {
        return Err("Name at least one label in `labels` or `remove`.".into());
    }
    if let Some(both) = add.iter().find(|a| remove.iter().any(|r| same(a, r))) {
        return Err(format!("`{both}` is both added and removed."));
    }
    Ok(Job::Labels { issue, add, remove })
}

/// Label names, trimmed and without repeats. GitHub compares them without
/// case, and so does this.
fn label_names(list: &[String]) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = Vec::new();
    for name in list {
        let name = name.trim();
        if name
            .split(['/', '\\'])
            .any(|part| matches!(part, "." | ".."))
        {
            return Err("A label cannot contain a . or .. path segment.".into());
        }
        if name.is_empty()
            || name.chars().count() > MAX_LABEL
            || name.chars().any(|c| c.is_control() || c == ',')
        {
            return Err(format!(
                "`{name}` is not a label name: one line of at most {MAX_LABEL} characters, no commas."
            ));
        }
        if !names.iter().any(|n| same(n, name)) {
            if names.len() == MAX_LABELS {
                return Err(format!("At most {MAX_LABELS} labels at once."));
            }
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The colour a new label gets, after the names Sugento's own repo uses:
/// "P1 now", "P2 next", "bug", "area:..." and so on.
pub fn color_for(name: &str) -> &'static str {
    let name = name.to_lowercase();
    let starts = |prefix: &str| name.starts_with(prefix);
    if starts("p0") || starts("p1") || name == "bug" {
        "D73A4A"
    } else if starts("p2") {
        "F97316"
    } else if starts("p3") || starts("p4") {
        "EAB308"
    } else if starts("area:") || starts("area/") {
        "22C55E"
    } else if name == "epic" {
        "6366F1"
    } else if name == "feature" || name == "enhancement" {
        "8B7CF6"
    } else if name == "docs" || name == "documentation" {
        "0EA5E9"
    } else {
        "9CA3AF"
    }
}

/// How `gh` is run: for real in the app, faked in the tests.
trait Gh {
    fn repo(&self) -> &str;

    /// Runs `gh` with these arguments; the output, or what went wrong.
    fn call(&mut self, args: Vec<String>) -> impl Future<Output = Result<String, String>> + Send;
}

/// `gh` in a repo folder, through `safe_git`.
pub struct RealGh {
    dir: PathBuf,
    repo: String,
    deadline: tokio::time::Instant,
}

impl RealGh {
    pub fn new(repo: &crate::model::Repo) -> Result<Self, String> {
        // A folder may be registered in more than one project. Keep this
        // lead's recorded owner/name for the entire job, across all calls.
        let slug = repo.github.as_deref().unwrap_or_default();
        let (owner, name) = slug
            .split_once('/')
            .ok_or("Your repo has no recorded GitHub address.")?;
        crate::add_repo::github_name(owner)?;
        crate::add_repo::github_name(name)?;
        Ok(Self {
            dir: repo.path.clone(),
            repo: slug.to_owned(),
            deadline: tokio::time::Instant::now() + WAIT,
        })
    }
}

impl Gh for RealGh {
    fn repo(&self) -> &str {
        &self.repo
    }

    fn call(&mut self, args: Vec<String>) -> impl Future<Output = Result<String, String>> + Send {
        let dir = self.dir.clone();
        let deadline = self.deadline;
        async move {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            // Preserve the new issue number if the final link times out.
            tokio::time::timeout_at(deadline, crate::github::run(&dir, &args))
                .await
                .unwrap_or_else(|_| Err("GitHub did not answer in time.".to_owned()))
        }
    }
}

/// Carries out a job in a repo folder, in the background.
pub async fn run(mut gh: RealGh, job: Job) -> Result<Done, String> {
    carry_out(&mut gh, &job)
        .await
        .map_err(|why| format!("{} failed: {why}", job.name()))
}

impl Job {
    fn name(&self) -> &'static str {
        match self {
            Job::SubIssue { .. } => "`sub_issue`",
            Job::Labels { .. } => "`set_labels`",
        }
    }
}

#[derive(serde::Deserialize)]
struct Issue {
    id: u64,
    url: String,
    parent_issue_url: Option<String>,
}

/// GitHub follows redirects for moved repos and transferred issues. Never
/// use a global issue id from a different repo, even under the same owner.
async fn local_issue(gh: &mut impl Gh, number: u64) -> Result<Issue, String> {
    let path = format!("issues/{number}");
    let reply = api(gh, "GET", &path, &[]).await?;
    let issue: Issue = serde_json::from_str(&reply)
        .map_err(|_| format!("GitHub sent incomplete details for #{number}."))?;
    let expected = format!("https://api.github.com/repos/{}/{path}", gh.repo());
    if !issue.url.eq_ignore_ascii_case(&expected) || issue.id == 0 {
        return Err(format!(
            "Issue #{number} is outside your repo or has moved."
        ));
    }
    Ok(issue)
}

/// The steps of a job, one `gh` call at a time.
async fn carry_out<G: Gh>(gh: &mut G, job: &Job) -> Result<Done, String> {
    match job {
        Job::SubIssue {
            parent,
            issue,
            title,
            body,
            labels,
        } => {
            let target = local_issue(gh, *parent).await?;
            let (number, id, made, previous) = match issue {
                Some(number) => {
                    let child = local_issue(gh, *number).await?;
                    let previous = child.parent_issue_url;
                    let prefix = format!("https://api.github.com/repos/{}/issues/", gh.repo());
                    if previous.as_ref().is_some_and(|url| {
                        !url.to_ascii_lowercase()
                            .starts_with(&prefix.to_ascii_lowercase())
                    }) {
                        return Err(format!("Issue #{number} has a parent outside your repo."));
                    }
                    make_labels(gh, labels).await?;
                    if !labels.is_empty() {
                        add_labels(gh, *number, labels).await?;
                    }
                    (*number, child.id, false, previous)
                }
                None => {
                    make_labels(gh, labels).await?;
                    let mut fields = vec![
                        "-f".to_owned(),
                        format!("title={title}"),
                        "-f".to_owned(),
                        format!("body={body}"),
                    ];
                    for label in labels {
                        fields.extend(["-f".to_owned(), format!("labels[]={label}")]);
                    }
                    #[derive(serde::Deserialize)]
                    struct Created {
                        number: u64,
                        id: u64,
                    }
                    let reply = api_owned(gh, "POST", "issues", fields)
                        .await
                        .map_err(|why| format!("{why} Check for the new issue before retrying."))?;
                    let created: Created = serde_json::from_str(&reply).map_err(|_| {
                        "GitHub sent incomplete issue details. Check for the new issue before retrying."
                    })?;
                    (created.number, created.id, true, None)
                }
            };
            let mut fields = vec!["-F".to_owned(), format!("sub_issue_id={id}")];
            if previous.is_some() {
                // Only replace a parent we saw in this repo.
                fields.extend(["-F".to_owned(), "replace_parent=true".to_owned()]);
            }
            let path = format!("issues/{parent}/sub_issues");
            if !previous.is_some_and(|url| url.eq_ignore_ascii_case(&target.url)) {
                match api_owned(gh, "POST", &path, fields).await {
                    Ok(_) => {}
                    // Already under this parent: nothing to do.
                    Err(why) if why.contains("duplicate sub-issues") => {}
                    Err(why) if made => {
                        return Err(format!(
                            "issue #{number} was made, but could not be put under #{parent}: {why} Run `sub_issue` with \"issue\":{number}."
                        ));
                    }
                    Err(why) => return Err(why),
                }
            }
            let with = if labels.is_empty() {
                String::new()
            } else {
                format!(" (labels: {})", labels.join(", "))
            };
            Ok(if made {
                Done {
                    text: format!(
                        "Made issue #{number} \"{title}\" as a sub-issue of #{parent}{with}."
                    ),
                    wake: true,
                }
            } else {
                Done {
                    text: format!("Issue #{number} is now a sub-issue of #{parent}{with}."),
                    wake: false,
                }
            })
        }
        Job::Labels { issue, add, remove } => {
            local_issue(gh, *issue).await?;
            make_labels(gh, add).await?;
            if !add.is_empty() {
                add_labels(gh, *issue, add).await?;
            }
            for label in remove {
                let path = format!("issues/{issue}/labels/{}", encode(label));
                match api(gh, "DELETE", &path, &[]).await {
                    Ok(_) => {}
                    // It was not on the issue: just as good.
                    Err(why) if why.contains("Label does not exist") => {}
                    Err(why) => return Err(why),
                }
            }
            let mut parts = Vec::new();
            if !add.is_empty() {
                parts.push(format!("added {}", add.join(", ")));
            }
            if !remove.is_empty() {
                parts.push(format!("removed {}", remove.join(", ")));
            }
            Ok(Done {
                text: format!("Labels of #{issue}: {}.", parts.join("; ")),
                wake: false,
            })
        }
    }
}

/// Makes each label the repo does not have yet. One made meanwhile by
/// someone else is fine.
async fn make_labels<G: Gh>(gh: &mut G, names: &[String]) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    let have = api(gh, "GET", "labels", &["--paginate", "--jq", ".[].name"]).await?;
    let have: Vec<&str> = have.lines().map(str::trim).collect();
    for name in names {
        if have.iter().any(|h| same(h, name)) {
            continue;
        }
        let fields = vec![
            "-f".to_owned(),
            format!("name={name}"),
            "-f".to_owned(),
            format!("color={}", color_for(name)),
        ];
        match api_owned(gh, "POST", "labels", fields).await {
            Ok(_) => {}
            Err(why) if why.contains("already_exists") || why.contains("already exists") => {}
            // gh prints the detailed error code in the JSON body, but
            // stderr can say only "Validation Failed (HTTP 422)".
            Err(why) if why.contains("HTTP 422") => {
                let path = format!("labels/{}", encode(name));
                match api(gh, "GET", &path, &["--jq", ".name"]).await {
                    Ok(found) if same(found.trim(), name) => {}
                    Err(check) if !check.contains("HTTP 404") => {
                        return Err(format!("could not check the label `{name}`: {check}"));
                    }
                    _ => return Err(format!("could not make the label `{name}`: {why}")),
                }
            }
            Err(why) => return Err(format!("could not make the label `{name}`: {why}")),
        }
    }
    Ok(())
}

async fn add_labels<G: Gh>(gh: &mut G, issue: u64, names: &[String]) -> Result<(), String> {
    let mut fields = Vec::new();
    for name in names {
        fields.extend(["-f".to_owned(), format!("labels[]={name}")]);
    }
    api_owned(gh, "POST", &format!("issues/{issue}/labels"), fields)
        .await
        .map(|_| ())
}

async fn api<G: Gh>(gh: &mut G, method: &str, path: &str, rest: &[&str]) -> Result<String, String> {
    let rest = rest.iter().map(|s| (*s).to_owned()).collect();
    api_owned(gh, method, path, rest).await
}

/// One REST call on the lead's recorded GitHub repo. Pin the API host too:
/// `gh api` otherwise takes it from the default account or GH_HOST.
/// Every value goes in as `key=value` after `-f` or `-F`, so nothing an agent
/// writes can become a flag.
async fn api_owned<G: Gh>(
    gh: &mut G,
    method: &str,
    path: &str,
    rest: Vec<String>,
) -> Result<String, String> {
    let mut args = vec![
        "api".to_owned(),
        "-X".to_owned(),
        method.to_owned(),
        format!("repos/{}/{path}", gh.repo()),
        "--hostname".to_owned(),
        "github.com".to_owned(),
    ];
    args.extend(rest);
    gh.call(args).await.map_err(|why| {
        let message = match Trouble::of(&why) {
            Trouble::RateLimited => {
                "GitHub's rate limit was reached. Wait for it to reset before trying again."
            }
            Trouble::SignedOut => "Sign in to GitHub with `gh auth login` before trying again.",
            Trouble::Offline => {
                "GitHub did not respond. Check your connection before trying again."
            }
            Trouble::Other if why.contains("HTTP 429") => {
                "GitHub received too many requests. Wait before trying again."
            }
            Trouble::Other if why.contains("HTTP 403") => {
                "GitHub refused access. Check your permissions."
            }
            Trouble::Other if why.contains("HTTP 404") => {
                "GitHub could not find this item or you lack access."
            }
            Trouble::Other if why.contains("--sugento-refused") => {
                "Sugento could not verify this repo's GitHub settings."
            }
            Trouble::Other if why.trim().is_empty() => "GitHub returned no explanation.",
            Trouble::Other => return format!("{method} {path}: {why}"),
        };
        // Keep the 404 detail so removing an absent label remains harmless.
        if why.contains("HTTP 404") {
            format!("{method} {path}: {message} {why}")
        } else {
            format!("{method} {path}: {message}")
        }
    })
}

/// A label name as one part of a URL path: "P1 now" is `P1%20now`.
fn encode(name: &str) -> String {
    let mut out = String::new();
    for byte in name.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The issue line of a card: `#12`, or `#12 of #5` for a sub-issue, as far
/// as the issues read from GitHub tell.
pub fn issue_line(issues: Option<&[crate::github::Issue]>, number: u64) -> String {
    let parent = issues
        .into_iter()
        .flatten()
        .find(|issue| issue.number == number)
        .and_then(|issue| issue.parent);
    match parent {
        Some(parent) => format!("#{number} of #{parent}"),
        None => format!("#{number}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake GitHub: it keeps the repo's labels and the links it was asked
    /// for, and records every call. No network.
    #[derive(Default)]
    struct Fake {
        labels: Vec<String>,
        calls: Vec<Vec<String>>,
        moved: Option<&'static str>,
        parent: Option<&'static str>,
        /// (parent, sub-issue id)
        links: Vec<(u64, u64)>,
        /// A call whose path ends like this fails with this text.
        fail: Option<(String, String)>,
    }

    impl Gh for Fake {
        fn repo(&self) -> &str {
            "octo/web"
        }

        fn call(
            &mut self,
            args: Vec<String>,
        ) -> impl Future<Output = Result<String, String>> + Send {
            self.calls.push(args.clone());
            let reply = self.answer(&args);
            async move { reply }
        }
    }

    impl Fake {
        fn answer(&mut self, args: &[String]) -> Result<String, String> {
            assert_eq!(args[0], "api");
            let (method, path) = (args[2].as_str(), args[3].as_str());
            let path = path
                .strip_prefix("repos/octo/web/")
                .expect("every call names the folder's repo");
            if let Some((end, why)) = &self.fail
                && method == "POST"
                && path.ends_with(end.as_str())
            {
                return Err(why.clone());
            }
            let field = |key: &str| {
                args.iter()
                    .filter_map(|a| a.strip_prefix(&format!("{key}=")))
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            match (method, path) {
                ("GET", "labels") => Ok(self.labels.join("\n")),
                ("POST", "labels") => {
                    let name = field("name").remove(0);
                    if self.labels.iter().any(|l| same(l, &name)) {
                        return Err("gh: Validation Failed (HTTP 422)".into());
                    }
                    self.labels.push(name);
                    Ok(String::new())
                }
                ("POST", "issues") => {
                    for label in field("labels[]") {
                        assert!(self.labels.contains(&label), "{label} used before made");
                    }
                    Ok(r#"{"number":14,"id":9014}"#.into())
                }
                ("GET", "labels/bug") if self.labels.iter().any(|l| same(l, "bug")) => {
                    Ok("Bug\n".to_owned())
                }
                ("GET", "labels/bug") => Err("Not Found (HTTP 404)".into()),
                ("GET", p) if p.starts_with("issues/") => {
                    let repo = if self.moved == Some(p) {
                        "elsewhere/web"
                    } else {
                        "octo/web"
                    };
                    Ok(serde_json::json!({
                        "url": format!("https://api.github.com/repos/{repo}/{p}"),
                        "id": 9007,
                        "parent_issue_url": self.parent,
                    })
                    .to_string())
                }
                ("POST", p) if p.ends_with("/sub_issues") => {
                    let parent = p.split('/').nth(1).unwrap().parse().unwrap();
                    let id = field("sub_issue_id").remove(0).parse().unwrap();
                    if self.links.contains(&(parent, id)) {
                        return Err("Issue may not contain duplicate sub-issues".into());
                    }
                    self.links.push((parent, id));
                    Ok("{}".into())
                }
                ("POST", p) if p.ends_with("/labels") => {
                    for label in field("labels[]") {
                        assert!(self.labels.contains(&label), "{label} used before made");
                    }
                    Ok("[]".into())
                }
                ("DELETE", p) if p.contains("/labels/") => Ok(String::new()),
                other => panic!("unexpected call {other:?}"),
            }
        }
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn new_sub(labels: &[&str]) -> Job {
        Job::SubIssue {
            parent: 5,
            issue: None,
            title: "Login page".into(),
            body: "What done looks like.".into(),
            labels: strings(labels),
        }
    }

    #[test]
    fn a_new_sub_issue_is_made_labelled_and_put_under_its_parent() {
        let mut gh = Fake {
            labels: strings(&["bug"]),
            ..Fake::default()
        };
        let done = block_on(carry_out(
            &mut gh,
            &new_sub(&["bug", "P2 next", "area:web"]),
        ))
        .unwrap();
        assert!(done.wake, "the lead needs the new number");
        assert_eq!(
            done.text,
            "Made issue #14 \"Login page\" as a sub-issue of #5 (labels: bug, P2 next, area:web)."
        );
        assert_eq!(gh.labels, ["bug", "P2 next", "area:web"]);
        assert_eq!(gh.links, [(5, 9014)]);
        // The new issue is linked by its id, never with `replace_parent`.
        let link = gh.calls.last().unwrap();
        assert!(!link.iter().any(|a| a.starts_with("replace_parent")));
    }

    #[test]
    fn labels_are_made_once_and_running_again_is_harmless() {
        let mut gh = Fake {
            parent: Some("https://api.github.com/repos/octo/web/issues/6"),
            ..Fake::default()
        };
        let job = Job::SubIssue {
            parent: 5,
            issue: Some(7),
            title: String::new(),
            body: String::new(),
            labels: strings(&["P1 now"]),
        };
        let first = block_on(carry_out(&mut gh, &job)).unwrap();
        assert!(!first.wake);
        assert_eq!(
            first.text,
            "Issue #7 is now a sub-issue of #5 (labels: P1 now)."
        );
        let made = |gh: &Fake| {
            gh.calls
                .iter()
                .filter(|c| c[2] == "POST" && c[3] == "repos/octo/web/labels")
                .count()
        };
        assert_eq!(made(&gh), 1);
        // Only a parent in this repo may be replaced.
        assert!(
            gh.calls
                .last()
                .unwrap()
                .contains(&"replace_parent=true".to_owned())
        );
        gh.parent = Some("https://api.github.com/repos/octo/web/issues/5");
        // The same again: no second label, no error for the existing link.
        let again = block_on(carry_out(&mut gh, &job)).unwrap();
        assert_eq!(again, first);
        assert_eq!(made(&gh), 1);
        assert_eq!(gh.labels, ["P1 now"]);
        assert_eq!(gh.links, [(5, 9007)]);
        assert_eq!(
            gh.calls
                .iter()
                .filter(|c| c[3].ends_with("/sub_issues"))
                .count(),
            1
        );
    }

    #[test]
    fn moved_issues_and_foreign_parents_are_refused_before_any_write() {
        let job = sub_issue(5, Some(7), None, "", &strings(&["bug"])).unwrap();
        for (moved, parent) in [
            (Some("issues/5"), None),
            (Some("issues/7"), None),
            (
                None,
                Some("https://api.github.com/repos/octo/other/issues/5"),
            ),
            (
                None,
                Some("https://api.github.com/repos/other/web/issues/5"),
            ),
        ] {
            let mut gh = Fake {
                moved,
                parent,
                ..Fake::default()
            };
            assert!(block_on(carry_out(&mut gh, &job)).is_err());
            assert!(gh.calls.iter().all(|c| c[2] == "GET"));
        }
        let mut gh = Fake {
            moved: Some("issues/7"),
            ..Fake::default()
        };
        let labels = set_labels(7, &strings(&["bug"]), &[]).unwrap();
        assert!(block_on(carry_out(&mut gh, &labels)).is_err());
        assert_eq!(gh.calls.len(), 1);
    }

    #[test]
    fn a_label_made_by_someone_else_meanwhile_is_fine() {
        struct Racy(Fake);
        impl Gh for Racy {
            fn repo(&self) -> &str {
                self.0.repo()
            }

            fn call(
                &mut self,
                args: Vec<String>,
            ) -> impl Future<Output = Result<String, String>> + Send {
                // The list is read before another agent makes the label.
                let reply = if args[2] == "GET" && args[3] == "repos/octo/web/labels" {
                    self.0.labels.push("bug".into());
                    Ok(String::new())
                } else {
                    self.0.answer(&args)
                };
                async move { reply }
            }
        }
        let mut gh = Racy(Fake::default());
        let job = Job::Labels {
            issue: 3,
            add: strings(&["bug"]),
            remove: Vec::new(),
        };
        let done = block_on(carry_out(&mut gh, &job)).unwrap();
        assert_eq!(done.text, "Labels of #3: added bug.");
    }

    #[test]
    fn a_validation_failure_without_the_label_is_still_an_error() {
        let mut gh = Fake {
            fail: Some(("labels".into(), "gh: Validation Failed (HTTP 422)".into())),
            ..Fake::default()
        };
        let job = set_labels(3, &strings(&["bug"]), &[]).unwrap();
        let why = block_on(carry_out(&mut gh, &job)).unwrap_err();
        assert!(why.contains("could not make the label"), "{why}");
        assert!(gh.calls.last().unwrap()[3].ends_with("/labels/bug"));
    }

    #[test]
    fn labels_are_added_and_removed_by_name() {
        let mut gh = Fake {
            labels: strings(&["P2 next"]),
            ..Fake::default()
        };
        let job = Job::Labels {
            issue: 3,
            add: strings(&["P1 now"]),
            remove: strings(&["P2 next"]),
        };
        let done = block_on(carry_out(&mut gh, &job)).unwrap();
        assert_eq!(done.text, "Labels of #3: added P1 now; removed P2 next.");
        assert!(!done.wake);
        let last = gh.calls.last().unwrap();
        assert_eq!(
            last[..4],
            strings(&[
                "api",
                "-X",
                "DELETE",
                "repos/octo/web/issues/3/labels/P2%20next"
            ])
        );
        // A new label gets the colour of its kind.
        let made = gh
            .calls
            .iter()
            .find(|c| c[2] == "POST" && c[3] == "repos/octo/web/labels");
        assert!(made.unwrap().contains(&"color=D73A4A".to_owned()));
    }

    #[test]
    fn a_failure_says_what_was_done_already() {
        let mut gh = Fake {
            fail: Some(("/sub_issues".into(), "Not Found".into())),
            ..Fake::default()
        };
        let why = block_on(carry_out(&mut gh, &new_sub(&[]))).unwrap_err();
        assert!(why.contains("#14 was made"), "{why}");
        assert!(why.contains("\"issue\":14"), "{why}");
    }

    #[test]
    fn rate_limits_preserve_the_new_number_and_explain_when_to_retry() {
        for error in ["gh: secondary rate limit (HTTP 403)", "gh: HTTP 429"] {
            let mut gh = Fake {
                fail: Some(("/sub_issues".into(), error.into())),
                ..Fake::default()
            };
            let why = block_on(carry_out(&mut gh, &new_sub(&[]))).unwrap_err();
            assert!(
                why.contains("Wait") && why.contains("\"issue\":14"),
                "{why}"
            );
        }
    }

    #[test]
    fn agent_text_never_becomes_a_flag() {
        let mut gh = Fake::default();
        let job = Job::SubIssue {
            parent: 5,
            issue: None,
            title: "--repo evil/x".into(),
            body: "-F x=@/etc/passwd".into(),
            labels: strings(&["--paginate"]),
        };
        block_on(carry_out(&mut gh, &job)).unwrap();
        for call in &gh.calls {
            assert_eq!(&call[4..6], ["--hostname", "github.com"]);
            for (at, arg) in call.iter().enumerate().skip(6) {
                if arg.starts_with('-') {
                    // Only our own flags, each followed by our own key.
                    assert!(
                        ["-f", "-F", "--jq", "--paginate"].contains(&arg.as_str()),
                        "{call:?}"
                    );
                    if arg == "-f" || arg == "-F" {
                        assert!(!call[at + 1].starts_with('-'), "{call:?}");
                        if arg == "-F" {
                            assert!(call[at + 1].starts_with("sub_issue_id="));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn requests_are_checked_before_github_is_asked() {
        let sub = |parent, issue, title: Option<&str>, labels: &[&str]| {
            Job::of(&Action::SubIssue {
                parent,
                issue,
                title: title.map(str::to_owned),
                body: String::new(),
                labels: strings(labels),
            })
            .unwrap()
        };
        assert!(sub(5, None, None, &[]).is_err());
        assert!(sub(5, Some(5), None, &[]).is_err());
        assert!(sub(5, Some(6), Some("t"), &[]).is_err());
        assert!(sub(0, Some(6), None, &[]).is_err());
        assert!(sub(5, None, Some("a\nb"), &[]).is_err());
        assert!(sub(5, None, Some("t"), &["a,b"]).is_err());
        assert!(sub(5, None, Some("t"), &[".."]).is_err());
        assert!(sub(5, None, Some("t"), &["area/../x"]).is_err());
        assert!(sub(5, None, Some("t"), &[" "]).is_err());
        let many: Vec<String> = (0..11).map(|n| format!("l{n}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(sub(5, None, Some("t"), &many).is_err());
        assert_eq!(
            sub(5, None, Some(" t "), &["bug", "Bug", " P1 now "]),
            Ok(Job::SubIssue {
                parent: 5,
                issue: None,
                title: "t".into(),
                body: String::new(),
                labels: strings(&["bug", "P1 now"]),
            })
        );
        let labels = |add: &[&str], remove: &[&str]| {
            Job::of(&Action::SetLabels {
                issue: 3,
                labels: strings(add),
                remove: strings(remove),
            })
            .unwrap()
        };
        assert!(labels(&[], &[]).is_err());
        assert!(labels(&["bug"], &["BUG"]).is_err());
        assert!(labels(&["bug"], &[]).is_ok());
        assert!(Job::of(&Action::Report { text: "x".into() }).is_none());
    }

    #[test]
    fn colours_follow_the_kind_of_label() {
        assert_eq!(color_for("P1 now"), "D73A4A");
        assert_eq!(color_for("P2 next"), "F97316");
        assert_eq!(color_for("area:autopilot"), "22C55E");
        assert_eq!(color_for("feature"), "8B7CF6");
        assert_eq!(color_for("something"), "9CA3AF");
    }

    #[test]
    fn a_card_names_the_parent_of_its_issue() {
        let issues = vec![crate::github::Issue {
            number: 12,
            parent: Some(5),
            ..Default::default()
        }];
        assert_eq!(issue_line(Some(issues.as_slice()), 12), "#12 of #5");
        let plain = crate::github::Issue {
            number: 12,
            ..Default::default()
        };
        assert_eq!(issue_line(Some(&[plain]), 12), "#12");
        assert_eq!(issue_line(Some(issues.as_slice()), 13), "#13");
        assert_eq!(issue_line(None, 12), "#12");
    }
}
