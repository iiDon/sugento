//! The data of the app: projects, repos, agents and board cards.
//! Everything here is saved to disk, except fields marked `serde(skip)`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub type AgentId = u64;

/// Which command-line tool runs the agent. Each uses the subscription the
/// user is already logged in to.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Codex,
    Gemini,
}

/// A provider plus a model name, written as `claude:haiku` or `codex:gpt-5`.
/// An empty model means "the tool's own default".
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ModelSpec {
    pub provider: Provider,
    pub model: String,
}

impl ModelSpec {
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        let (provider, model) = match raw.split_once(':') {
            Some((p, m)) => (p.trim().to_lowercase(), m.trim().to_owned()),
            None if raw.eq_ignore_ascii_case("codex") => ("codex".to_owned(), String::new()),
            None if raw.eq_ignore_ascii_case("claude") => ("claude".to_owned(), String::new()),
            None if raw.eq_ignore_ascii_case("gemini") => ("gemini".to_owned(), String::new()),
            None => ("claude".to_owned(), raw.to_owned()),
        };
        let provider = match provider.as_str() {
            "claude" => Provider::Claude,
            "codex" => Provider::Codex,
            "gemini" => Provider::Gemini,
            _ => return None,
        };
        Some(Self { provider, model })
    }

    pub fn label(&self) -> String {
        let provider = match self.provider {
            Provider::Claude => "claude",
            Provider::Codex => "codex",
            Provider::Gemini => "gemini",
        };
        if self.model.is_empty() {
            provider.to_owned()
        } else {
            format!("{provider}:{}", self.model)
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum Role {
    /// The one orchestrator of the project. The user mostly talks to this one.
    Chief,
    /// Team lead of one repo.
    Lead { repo: usize },
    /// Does one task in its own worktree.
    Worker { repo: usize, card: u64 },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum Who {
    User,
    Agent,
    /// A message that came from another agent (its address).
    From(String),
    System,
    /// One step the agent took, such as "Editing main.rs".
    Tool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entry {
    pub who: Who,
    pub text: String,
}

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Agent {
    pub id: AgentId,
    /// The address other agents use: `chief`, `lead:web`, `worker:7`.
    pub name: String,
    pub role: Role,
    pub spec: ModelSpec,
    pub cwd: PathBuf,
    /// Session id of the command-line tool, so the next turn continues the same chat.
    pub session: Option<String>,
    /// True once the agent has been given its role instructions.
    pub primed: bool,
    /// False while a worker's worktree is still being created.
    #[serde(default = "yes")]
    pub ready: bool,
    pub needs_user: bool,
    pub transcript: Vec<Entry>,
    /// Messages waiting for the agent's next turn. A non-empty inbox starts a turn.
    pub inbox: VecDeque<String>,
    /// Extra info added to the next turn without starting one.
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(skip)]
    pub busy: bool,
    #[serde(skip)]
    pub activity: String,
    #[serde(skip)]
    pub turn_text: String,
    /// The message being written right now, shown while it streams in.
    #[serde(skip)]
    pub live: String,
}

impl Agent {
    pub fn new(id: AgentId, name: String, role: Role, spec: ModelSpec, cwd: PathBuf) -> Self {
        Self {
            id,
            name,
            role,
            spec,
            cwd,
            session: None,
            primed: false,
            ready: true,
            needs_user: false,
            transcript: Vec::new(),
            inbox: VecDeque::new(),
            notes: Vec::new(),
            busy: false,
            activity: String::new(),
            turn_text: String::new(),
            live: String::new(),
        }
    }

    pub fn push(&mut self, who: Who, text: impl Into<String>) {
        self.transcript.push(Entry {
            who,
            text: text.into(),
        });
        // Keep the saved file small.
        if self.transcript.len() > 400 {
            self.transcript.drain(0..100);
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Working,
    NeedsYou,
    InReview,
    Ready,
}

impl Column {
    pub const ALL: [Column; 4] = [
        Column::Working,
        Column::InReview,
        Column::NeedsYou,
        Column::Ready,
    ];

    /// One line that says what a card in this column is waiting for.
    pub fn hint(self) -> &'static str {
        match self {
            Column::Working => "An agent is writing the code",
            Column::InReview => "Pull request is open; checks and review are running",
            Column::NeedsYou => "Waiting for a decision from you",
            Column::Ready => "All green; merge when you like",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Column::Working => "Building",
            Column::NeedsYou => "Your call",
            Column::InReview => "Checking",
            Column::Ready => "Ready to ship",
        }
    }
}

/// What GitHub says about a pull request. The board trusts this, not the agents.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PrInfo {
    pub number: u64,
    pub branch: String,
    /// OPEN, MERGED or CLOSED.
    pub state: String,
    /// APPROVED, CHANGES_REQUESTED, REVIEW_REQUIRED or empty.
    pub review: String,
    /// MERGEABLE, CONFLICTING or UNKNOWN.
    pub mergeable: String,
    pub checks_total: u32,
    pub checks_passed: u32,
    pub checks_failed: u32,
}

impl PrInfo {
    /// The column and footer text for a card with this pull request.
    /// The bool says "this is a problem the worker should try to fix".
    pub fn placement(&self) -> (Column, String, bool) {
        if self.state == "CLOSED" {
            return (Column::NeedsYou, "PR closed".into(), false);
        }
        if self.checks_failed > 0 {
            return (Column::NeedsYou, "CI failing".into(), true);
        }
        if self.review == "CHANGES_REQUESTED" {
            return (Column::NeedsYou, "Changes requested".into(), true);
        }
        if self.mergeable == "CONFLICTING" {
            return (Column::NeedsYou, "Merge conflict".into(), true);
        }
        if self.checks_passed < self.checks_total {
            let text = format!("{}/{} passed", self.checks_passed, self.checks_total);
            return (Column::InReview, text, false);
        }
        if self.review == "REVIEW_REQUIRED" {
            return (Column::InReview, "Awaiting review".into(), false);
        }
        (Column::Ready, "Mergeable".into(), false)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Card {
    pub id: u64,
    pub repo: usize,
    pub title: String,
    pub branch: String,
    pub worktree: PathBuf,
    pub worker: AgentId,
    /// The GitHub issue the task belongs to, if the lead named one.
    #[serde(default)]
    pub issue: Option<u64>,
    pub pr: Option<PrInfo>,
    pub column: Column,
    pub label: String,
    /// Unix seconds of the last column change.
    pub updated: u64,
    pub needs_user: bool,
    pub needs_label: String,
    /// The worker said it finished.
    pub done: bool,
    /// The last problem we already told the worker about, so we tell it once.
    pub last_alert: String,
    pub fix_attempts: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Repo {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Project {
    pub name: String,
    pub repos: Vec<Repo>,
    pub agents: Vec<Agent>,
    pub cards: Vec<Card>,
    /// Model of the chief and the leads.
    pub chief_spec: ModelSpec,
    /// Models the leads may pick for workers. The first is the default.
    pub worker_specs: Vec<ModelSpec>,
    /// Let agents run any command without asking.
    pub full_access: bool,
    pub next_id: u64,
    /// How many agents may run at the same time, to protect usage limits.
    #[serde(default = "default_parallel")]
    pub max_running: usize,
    /// How often a worker is asked to fix its own pull request before the
    /// card goes to "Your call".
    #[serde(default = "default_fix_tries")]
    pub max_fix: u32,
}

fn default_parallel() -> usize {
    5
}

fn default_fix_tries() -> u32 {
    3
}

fn default_scale() -> f32 {
    1.0
}

impl Project {
    pub fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn agent(&self, id: AgentId) -> Option<&Agent> {
        self.agents.iter().find(|a| a.id == id)
    }

    pub fn agent_mut(&mut self, id: AgentId) -> Option<&mut Agent> {
        self.agents.iter_mut().find(|a| a.id == id)
    }

    pub fn chief(&self) -> Option<&Agent> {
        self.agents.iter().find(|a| a.role == Role::Chief)
    }

    pub fn lead_of(&self, repo: usize) -> Option<&Agent> {
        self.agents.iter().find(|a| a.role == Role::Lead { repo })
    }

    /// Finds an agent by its address, such as `lead:web`.
    pub fn resolve(&self, name: &str) -> Option<AgentId> {
        let name = name.trim().to_lowercase();
        self.agents
            .iter()
            .find(|a| a.name.to_lowercase() == name)
            .map(|a| a.id)
    }

    /// Who an agent reports to: workers to their lead, leads to the chief.
    pub fn parent_of(&self, id: AgentId) -> Option<AgentId> {
        match self.agent(id)?.role {
            Role::Chief => None,
            Role::Lead { .. } => self.chief().map(|a| a.id),
            Role::Worker { repo, .. } => self.lead_of(repo).map(|a| a.id),
        }
    }

    pub fn addresses(&self) -> String {
        let names: Vec<&str> = self.agents.iter().map(|a| a.name.as_str()).collect();
        names.join(", ")
    }

    /// Puts a message in an agent's inbox. Its next turn starts when it is free.
    pub fn deliver(&mut self, to: AgentId, from: &str, text: &str) {
        if let Some(agent) = self.agent_mut(to) {
            agent.inbox.push_back(format!("[from {from}] {text}"));
            let who = if from == "user" {
                Who::User
            } else if from == "system" {
                Who::System
            } else {
                Who::From(from.to_owned())
            };
            agent.push(who, text);
        }
    }

    /// Works out the column and footer text of every card.
    pub fn refresh_cards(&mut self) {
        let agents = &self.agents;
        for card in &mut self.cards {
            let worker = agents.iter().find(|a| a.id == card.worker);
            let busy = worker.is_some_and(|a| a.busy || !a.inbox.is_empty());
            let (column, label) = if card.needs_user {
                (Column::NeedsYou, card.needs_label.clone())
            } else if busy {
                let activity = worker.map(|a| a.activity.clone()).unwrap_or_default();
                let label = if activity.is_empty() {
                    "Working".to_owned()
                } else {
                    activity
                };
                (Column::Working, label)
            } else if let Some(pr) = &card.pr {
                let (column, label, _) = pr.placement();
                (column, label)
            } else if card.done && now().saturating_sub(card.updated) < PR_GRACE {
                // The worker just finished; GitHub is asked for its pull
                // request in a moment, so do not raise an alarm yet.
                (Column::InReview, "Looking for the pull request".to_owned())
            } else if card.done {
                (Column::NeedsYou, "Finished without a PR".to_owned())
            } else {
                (Column::NeedsYou, "Stopped early".to_owned())
            };
            // Waiting for the pull request must not restart its own clock.
            let waiting = column == Column::InReview && card.pr.is_none();
            if column != card.column && !(waiting && card.column == Column::InReview) {
                card.updated = now();
            }
            card.column = column;
            card.label = label;
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct State {
    pub projects: Vec<Project>,
    pub current: Option<usize>,
    /// Zoom of the whole window.
    #[serde(default = "default_scale")]
    pub scale: f32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            current: None,
            scale: 1.0,
        }
    }
}

/// Seconds a finished card may wait for its pull request to show up.
const PR_GRACE: u64 = 60;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// "11m ago" style text.
pub fn ago(then: u64) -> String {
    let secs = now().saturating_sub(then);
    if secs < 60 {
        "now".to_owned()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

/// Makes a string safe as a branch or address part.
pub fn slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '/' | '_' | '.') {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches(|c| c == '-' || c == '/').to_owned();
    if out.is_empty() {
        "task".to_owned()
    } else {
        out
    }
}
