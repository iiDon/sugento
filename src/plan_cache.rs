//! The issues the Plan tab shows. The last result of each repo is kept in
//! memory and in `plan-cache.json`, so the tab draws at once while GitHub is
//! asked in the background. The file can be deleted at any time.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use iced::Task;
use serde::{Deserialize, Serialize};

use crate::github::{self, Issue};
use crate::{App, Message, model, store};

/// Opening the tab asks GitHub again once saved data is this old (seconds).
const FRESH: u64 = 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Saved {
    /// When GitHub answered, in Unix seconds.
    pub at: u64,
    pub issues: Vec<Issue>,
}

/// Saved results by repo folder.
type Cache = HashMap<String, Saved>;

fn file() -> Option<PathBuf> {
    Some(store::folder()?.join("plan-cache.json"))
}

/// A missing or damaged file is an empty cache: the tab then loads afresh.
fn load(path: &Path) -> Cache {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(path: &Path, cache: &Cache) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // A second file first, so a crash never leaves half a file.
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_string(cache)?)?;
    std::fs::rename(&temporary, path)
}

/// Why GitHub did not answer, as far as the user can do something about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    Offline,
    SignedOut,
    RateLimited,
    Other,
}

impl Trouble {
    /// Reads the message `gh` printed.
    pub fn of(error: &str) -> Trouble {
        let error = error.to_lowercase();
        let any = |words: &[&str]| words.iter().any(|word| error.contains(word));
        if any(&["rate limit", "rate_limited"]) {
            Trouble::RateLimited
        } else if any(&[
            "gh auth login",
            "http 401",
            "bad credentials",
            "not logged in",
        ]) {
            Trouble::SignedOut
        } else if any(&[
            "error connecting to",
            "check your internet connection",
            "dial tcp",
            "no such host",
            "could not resolve host",
            "connection refused",
            "network is unreachable",
            "proxyconnect",
            "i/o timeout",
            "tls handshake timeout",
            "did not answer in time",
        ]) {
            Trouble::Offline
        } else {
            Trouble::Other
        }
    }
}

/// The line above the table.
#[derive(Debug, Default, PartialEq)]
pub struct Status {
    pub text: String,
    /// True when `text` reports a failure.
    pub failed: bool,
    pub refreshing: bool,
}

#[derive(Default)]
pub struct Plan {
    /// Read from disk the first time it is needed.
    cache: Option<Cache>,
    /// Repos GitHub is being asked about right now.
    pending: HashSet<PathBuf>,
    /// What went wrong the last time, by repo.
    errors: HashMap<PathBuf, String>,
    /// Repos to ask again, however new their saved data is.
    stale: HashSet<PathBuf>,
}

fn key(repo: &Path) -> String {
    repo.to_string_lossy().into_owned()
}

impl Plan {
    fn cache(&mut self) -> &mut Cache {
        self.cache
            .get_or_insert_with(|| file().map(|path| load(&path)).unwrap_or_default())
    }

    fn saved(&self, repo: &Path) -> Option<&Saved> {
        self.cache.as_ref()?.get(&key(repo))
    }

    pub fn loading(&self, repo: &Path) -> bool {
        self.pending.contains(repo)
    }

    /// Whether GitHub should be asked about this repo now.
    fn wanted(&self, repo: &Path, force: bool, now: u64) -> bool {
        !self.pending.contains(repo)
            && (force
                || self.stale.contains(repo)
                || self.errors.contains_key(repo)
                || self
                    .saved(repo)
                    .is_none_or(|saved| now.saturating_sub(saved.at) >= FRESH))
    }

    fn start(&mut self, repo: &Path) {
        self.pending.insert(repo.to_owned());
        self.stale.remove(repo);
    }

    /// Keeps an answer. A failure leaves the saved data as it was.
    fn arrived(&mut self, repo: &Path, found: Result<Vec<Issue>, String>, now: u64) {
        self.pending.remove(repo);
        match found {
            Ok(issues) => {
                self.errors.remove(repo);
                self.cache().insert(key(repo), Saved { at: now, issues });
            }
            Err(error) => {
                self.errors.insert(repo.to_owned(), error);
            }
        }
    }

    pub fn mark_stale(&mut self, repos: impl IntoIterator<Item = PathBuf>) {
        self.stale.extend(repos);
    }

    /// For the demo: sample data of a given age, never written to disk.
    pub fn sample(&mut self, repos: &[PathBuf], at: u64, refreshing: bool) {
        let cache = self.cache.get_or_insert_default();
        for repo in repos {
            cache.insert(
                key(repo),
                Saved {
                    at,
                    issues: Vec::new(),
                },
            );
            if refreshing {
                self.pending.insert(repo.clone());
            }
        }
    }

    /// What to say about the repos on screen, given as (name, folder).
    pub fn status(&self, repos: &[(&str, &Path)], now: u64) -> Status {
        let refreshing = repos.iter().any(|(_, path)| self.pending.contains(*path));
        // The oldest data on screen is the honest age.
        let oldest = repos
            .iter()
            .filter_map(|(_, path)| self.saved(path))
            .map(|saved| saved.at)
            .min();
        let age = oldest.map(|at| format!("Updated {}", ago(now.saturating_sub(at))));
        if refreshing {
            return Status {
                text: match age {
                    Some(age) => format!("{age} · Refreshing…"),
                    None => "Loading from GitHub…".to_owned(),
                },
                failed: false,
                refreshing,
            };
        }
        let failure = repos.iter().find_map(|(name, path)| {
            let error = self.errors.get(*path)?;
            Some((*name, *path, error))
        });
        let Some((name, path, error)) = failure else {
            return Status {
                text: age.unwrap_or_default(),
                ..Status::default()
            };
        };
        let showing = match self.saved(path) {
            Some(saved) => format!("showing saved data from {}", clock(saved.at, now)),
            None => "nothing saved yet".to_owned(),
        };
        let mut text = match Trouble::of(error) {
            Trouble::Offline => {
                format!("Offline - {showing}. Check your internet connection, then press Refresh.")
            }
            Trouble::SignedOut => format!(
                "GitHub sign-in needed - {showing}. Run `gh auth login` in a terminal, then press Refresh."
            ),
            Trouble::RateLimited => format!(
                "GitHub's rate limit is used up - {showing}. It resets within an hour; press Refresh then."
            ),
            Trouble::Other => format!(
                "GitHub could not be read - {showing}. Press Refresh to try again. ({})",
                error.lines().next().unwrap_or_default()
            ),
        };
        if repos.len() > 1 {
            text = format!("{name}: {text}");
        }
        Status {
            text,
            failed: true,
            refreshing,
        }
    }
}

fn ago(seconds: u64) -> String {
    match seconds {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86400),
    }
}

/// The local time of day, with the date when it is more than a day old.
fn clock(at: u64, now: u64) -> String {
    let format = if now.saturating_sub(at) < 86400 {
        "%H:%M"
    } else {
        "%d %b %H:%M"
    };
    chrono::DateTime::from_timestamp(at as i64, 0)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format(format)
                .to_string()
        })
        .unwrap_or_default()
}

impl App {
    /// Puts the saved issues of the open project on screen, then asks GitHub
    /// about each repo that needs it. `force` is the Refresh button.
    pub(crate) fn load_plan(&mut self, force: bool) -> Task<Message> {
        let started = std::time::Instant::now();
        let Some(paths) = self.project().map(|project| {
            let repos = project.repos.iter();
            repos.map(|repo| repo.path.clone()).collect::<Vec<_>>()
        }) else {
            return Task::none();
        };
        self.plan.cache();
        self.issues.clear();
        let now = model::now();
        let mut tasks = Vec::new();
        for (index, path) in paths.into_iter().enumerate() {
            if let Some(saved) = self.plan.saved(&path) {
                self.issues.insert(index, saved.issues.clone());
            }
            if self.plan.wanted(&path, force, now) {
                self.plan.start(&path);
                tasks.push(Task::perform(
                    github::list_issues(path.clone()),
                    move |found| Message::Issues(path.clone(), found),
                ));
            }
        }
        github::timing(|| {
            format!(
                "saved data of {} repo(s) ready in {:?}, asking GitHub about {}",
                self.issues.len(),
                started.elapsed(),
                tasks.len()
            )
        });
        Task::batch(tasks)
    }

    /// GitHub answered about the repo in `path`.
    pub(crate) fn plan_arrived(&mut self, path: PathBuf, found: Result<Vec<Issue>, String>) {
        let index = self
            .project()
            .and_then(|project| project.repos.iter().position(|repo| repo.path == path));
        if let (Some(index), Ok(issues)) = (index, &found) {
            self.issues.insert(index, issues.clone());
        }
        let ok = found.is_ok();
        self.plan.arrived(&path, found, model::now());
        if ok
            && !self.demo
            && let (Some(file), Some(cache)) = (file(), &self.plan.cache)
            && let Err(error) = save(&file, cache)
        {
            eprintln!("Could not save {}: {error}", file.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("sugento-plan-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        path
    }

    fn issue(number: u64) -> Issue {
        Issue {
            number,
            title: "Sample".to_owned(),
            open: true,
            labels: vec!["area:board".to_owned()],
            parent: Some(1),
            prs: vec![9],
            ..Issue::default()
        }
    }

    #[test]
    fn saved_data_comes_back() {
        let path = folder("round").join("plan-cache.json");
        let mut cache = Cache::new();
        cache.insert(
            "repo".to_owned(),
            Saved {
                at: 50,
                issues: vec![issue(3)],
            },
        );
        save(&path, &cache).unwrap();
        let back = load(&path);
        assert_eq!(back["repo"].at, 50);
        assert_eq!(back["repo"].issues[0].number, 3);
        assert_eq!(back["repo"].issues[0].prs, [9]);
        assert_eq!(back["repo"].issues[0].parent, Some(1));
    }

    #[test]
    fn a_damaged_or_missing_file_is_a_fresh_load() {
        let path = folder("bad").join("plan-cache.json");
        assert!(load(&path).is_empty());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{\"repo\":{\"at\":").unwrap();
        let cache = load(&path);
        assert!(cache.is_empty());
        let plan = Plan {
            cache: Some(cache),
            ..Plan::default()
        };
        assert!(plan.wanted(Path::new("repo"), false, 100));
        // The next answer writes over the damaged file.
        save(&path, &Cache::new()).unwrap();
        assert!(load(&path).is_empty());
    }

    /// A plan with data for `repo` from time 1000, then a failure.
    fn failed(error: &str) -> Status {
        let repo = Path::new("repo");
        let mut plan = Plan {
            cache: Some(Cache::new()),
            ..Plan::default()
        };
        plan.arrived(repo, Ok(vec![issue(2)]), 1000);
        plan.arrived(repo, Err(error.to_owned()), 1100);
        assert_eq!(plan.saved(repo).unwrap().issues.len(), 1);
        assert!(plan.wanted(repo, false, 1001));
        plan.status(&[("app", repo)], 1100)
    }

    #[test]
    fn offline_keeps_the_saved_data_and_says_what_to_do() {
        let status = failed(
            "error connecting to api.github.com\ncheck your internet connection or https://githubstatus.com",
        );
        assert!(status.failed);
        assert!(
            status
                .text
                .starts_with("Offline - showing saved data from ")
        );
        assert!(status.text.contains("Check your internet connection"));
    }

    #[test]
    fn signed_out_names_the_fix() {
        let status = failed("To get started with GitHub CLI, please run:  gh auth login");
        assert!(status.text.starts_with("GitHub sign-in needed"));
        assert!(status.text.contains("`gh auth login`"));
        assert_eq!(
            Trouble::of("gh: Bad credentials (HTTP 401)"),
            Trouble::SignedOut
        );
    }

    #[test]
    fn rate_limited_says_to_wait() {
        let status = failed("gh: API rate limit already exceeded for user ID 1.");
        assert!(status.text.starts_with("GitHub's rate limit is used up"));
        assert!(status.text.contains("resets within an hour"));
    }

    #[test]
    fn the_line_follows_the_refresh() {
        let repo = Path::new("repo");
        let repos = [("app", repo)];
        let mut plan = Plan {
            cache: Some(Cache::new()),
            ..Plan::default()
        };
        plan.start(repo);
        assert_eq!(plan.status(&repos, 0).text, "Loading from GitHub…");
        assert!(!plan.wanted(repo, true, 0));
        plan.arrived(repo, Ok(Vec::new()), 1000);
        assert_eq!(plan.status(&repos, 1010).text, "Updated just now");
        assert!(!plan.wanted(repo, false, 1030));
        assert!(plan.wanted(repo, true, 1030));
        assert!(plan.wanted(repo, false, 1060));
        plan.start(repo);
        assert_eq!(
            plan.status(&repos, 1120).text,
            "Updated 2m ago · Refreshing…"
        );
    }

    /// Times the real question and the saved copy for the repo this runs in.
    /// Needs a signed-in `gh`.
    #[test]
    #[ignore]
    fn live_timing() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let started = std::time::Instant::now();
        let issues = runtime.block_on(github::list_issues(repo)).unwrap();
        println!("fresh: {} issues in {:?}", issues.len(), started.elapsed());
        let path = folder("live").join("plan-cache.json");
        let cache = Cache::from([("repo".to_owned(), Saved { at: 0, issues })]);
        save(&path, &cache).unwrap();
        let started = std::time::Instant::now();
        let back = load(&path);
        println!(
            "saved: {} issues in {:?}",
            back["repo"].issues.len(),
            started.elapsed()
        );
    }
}
