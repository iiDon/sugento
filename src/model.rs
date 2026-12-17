//! The data of the app: projects, repos, agents and board cards.
//! Everything here is saved to disk, except fields marked `serde(skip)`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{card_tools, status};

pub type AgentId = u64;
/// Names one piece of mail in its project. Only the app gives them out.
pub type MailId = u64;

/// Which command-line tool runs the agent. Each uses the subscription the
/// user is already logged in to.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Codex,
    Gemini,
}

/// How hard a model may think, where the tool has such a setting.
pub const EFFORTS: [&str; 3] = ["low", "medium", "high"];

/// A provider plus a model name, written as `claude:haiku` or `codex:gpt-5`,
/// with `@high` and such behind it when an effort is set.
/// An empty model means "the tool's own default".
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ModelSpec {
    pub provider: Provider,
    pub model: String,
    /// One of `EFFORTS`; empty means the tool's own default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effort: String,
}

impl ModelSpec {
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let (raw, effort) = match raw.rsplit_once('@') {
            Some((rest, effort)) if EFFORTS.contains(&effort) => (rest, effort),
            _ => (raw, ""),
        };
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
        Some(Self {
            provider,
            model,
            effort: effort.to_owned(),
        })
    }

    pub fn label(&self) -> String {
        let provider = match self.provider {
            Provider::Claude => "claude",
            Provider::Codex => "codex",
            Provider::Gemini => "gemini",
        };
        let mut label = provider.to_owned();
        if !self.model.is_empty() {
            label = format!("{label}:{}", self.model);
        }
        if !self.effort.is_empty() {
            label = format!("{label}@{}", self.effort);
        }
        label
    }

    /// The same model, whatever its effort.
    pub fn same_model(&self, other: &Self) -> bool {
        self.provider == other.provider && self.model == other.model
    }
}

/// A click in the list of worker models: adds the model, drops it, or, when
/// only the effort differs, changes the effort.
pub fn toggle_model(picked: &mut Vec<String>, clicked: String) {
    let wanted = ModelSpec::parse(&clicked);
    let at = picked.iter().position(
        |p| matches!((ModelSpec::parse(p), &wanted), (Some(p), Some(w)) if p.same_model(w)),
    );
    match at {
        Some(at) if picked[at] == clicked => {
            picked.remove(at);
        }
        Some(at) => picked[at] = clicked,
        None => picked.push(clicked),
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

/// The chat thread an entry belongs to.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Thread {
    #[default]
    General,
    /// The thread of one card, by its id.
    Card(u64),
}

/// What follows the last `@` of a text being written, when that `@` starts a
/// word: the start of a card's name, for the picker.
pub fn mention_typed(input: &str) -> Option<(usize, &str)> {
    let at = input.rfind('@')?;
    let typed = &input[at + 1..];
    let word_start = input[..at]
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace);
    (word_start && !typed.contains('\n') && typed.chars().count() <= 40).then_some((at, typed))
}

/// Whether `text` (ignoring a leading quote or space) begins with `needle` as whole words.
fn starts_with_words(text: &str, needle: &str) -> bool {
    let text = text.trim_start_matches(|c: char| c.is_whitespace() || "\"'`*_".contains(c));
    text.starts_with(needle)
        && !text[needle.len()..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric)
}

/// The cards that have their own thread; see `Project::homes`.
pub struct Homes(std::collections::HashSet<u64>);

impl Homes {
    /// Where a message of this thread is shown: its card's while the card
    /// exists (open, or over and archived), else General.
    pub fn of(&self, thread: Thread) -> Thread {
        match thread {
            Thread::Card(id) if self.0.contains(&id) => thread,
            _ => Thread::General,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How often the open cards were collected, for the speed test.
    pub static HOMES_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Thread {
    fn is_general(&self) -> bool {
        *self == Thread::General
    }

    /// The key of the thread in `Agent::seen`: 0 is General.
    fn key(&self) -> u64 {
        match self {
            Thread::General => 0,
            Thread::Card(id) => *id,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entry {
    /// Names this entry in its agent's chat, and stays when older ones are
    /// dropped. See `Agent::last_entry`.
    #[serde(default)]
    pub id: u64,
    pub who: Who,
    pub text: String,
    /// When it was said, in seconds; 0 for messages from older versions.
    #[serde(default)]
    pub at: u64,
    /// What a reply asked the app to do, in short words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chips: Vec<String>,
    /// Set on a question to the user, with how it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<crate::question::Question>,
    /// Set on the lines of a repo the orchestrator adds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_line: Option<crate::add_repo::RepoLine>,
    /// Set on a status report, drawn as a card; `text` is the same in words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<crate::status_card::Report>,
    /// Set on an entry that was delivered as mail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail: Option<MailId>,
    /// The mail this one answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<MailId>,
    #[serde(default, skip_serializing_if = "Thread::is_general")]
    pub thread: Thread,
    /// Set on the quiet line that says a talk went on in a card's thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<u64>,
    /// An answer the user asked to have again (Retry, #34). It stays in the
    /// chat, folded as "Earlier answer", and counts nowhere else.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replaced: bool,
    /// Set on the line after a worker's turn that changed files: their names
    /// and counts, never the diff text (#97).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<crate::changes::Changes>,
}

fn yes() -> bool {
    true
}

/// What the orchestrator's chat for one card thread remembers.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ThreadChat {
    pub session: Option<String>,
    /// prompts::version of the instructions this chat was last given.
    #[serde(default)]
    pub instructions: String,
    /// What this chat was last told of its card and the project, so only a
    /// change is told again.
    #[serde(default)]
    pub told: crate::thread_brief::Told,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Agent {
    pub id: AgentId,
    /// The address other agents use: `chief`, `lead:web`, `worker:7`.
    pub name: String,
    pub role: Role,
    pub spec: ModelSpec,
    /// This lead keeps its own model and effort when the orchestrator changes.
    #[serde(default)]
    pub lead_override: bool,
    /// Ignore the old turn's session and retire its live process before the next turn.
    #[serde(skip)]
    pub tool_changed: bool,
    /// A failed MCP connection gives the next turn the block before we retry.
    #[serde(skip)]
    pub block_next: bool,
    pub cwd: PathBuf,
    /// Session id of the command-line tool, so the next turn continues the same chat.
    pub session: Option<String>,
    /// True once the agent has been given its role instructions.
    pub primed: bool,
    /// `prompts::version` of the instructions it was last given; empty means
    /// never, as in data saved before this was kept.
    #[serde(default)]
    pub instructions: String,
    /// False while a worker's worktree is still being created.
    #[serde(default = "yes")]
    pub ready: bool,
    pub needs_user: bool,
    /// Why the last turn failed; empty when it went well.
    #[serde(default)]
    pub error: String,
    /// The last turn ended with a report to the lead.
    #[serde(default)]
    pub reported: bool,
    /// Entries saved without an id get one while they are read.
    #[serde(deserialize_with = "numbered")]
    pub transcript: Vec<Entry>,
    /// The id of the newest chat entry; ids are never given twice.
    #[serde(default)]
    pub last_entry: u64,
    /// The newest entry the user has seen in each thread (key 0 is General,
    /// else the card id). Newer ones from the agent count as unread.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub seen: BTreeMap<u64, u64>,
    /// The orchestrator's own short chat for each open card thread (key is the
    /// card id). General keeps session.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub chats: BTreeMap<u64, ThreadChat>,
    /// How many decisions (`Project::decided`) the General chat has been
    /// told, so it hears each decision made in a card thread once.
    #[serde(default)]
    pub decided: u64,
    /// Lines evicted from the short card brief before General heard them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_decisions: Vec<(u64, String)>,
    /// The project goal the General chat was told (`Project::goal`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub goal_told: String,
    /// `Project::brief_edits` when the General chat was last told: a later
    /// edit by the user sends it the whole decisions list again.
    #[serde(default)]
    pub edits_told: u64,
    /// User edits made during this turn take priority over late tools and
    /// action blocks, including blocks recovered from the saved outbox.
    #[serde(default)]
    pub goal_edited: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_decisions: Vec<String>,
    /// The thread the agent's next words go to: where the user last wrote.
    #[serde(skip)]
    pub reply_thread: Thread,
    /// The thread the running turn's words go to: `reply_thread` as the turn
    /// started (or as the user wrote into it), so mail that arrives while it
    /// runs cannot move the rest of its reply.
    #[serde(skip)]
    pub turn_thread: Thread,
    /// `turn_thread` of the turn in flight, saved: a restart that cuts the
    /// turn continues it in the same thread.
    #[serde(default, skip_serializing_if = "Thread::is_general")]
    pub cut_thread: Thread,
    /// The message of the user that started the running turn, if one did
    /// (and not only mail).
    #[serde(skip)]
    pub turn_user_entry: Option<u64>,
    /// `last_entry` when the running turn started.
    #[serde(skip)]
    pub turn_mark: u64,
    /// Messages waiting for the agent's next turn. A non-empty inbox starts a turn.
    pub inbox: VecDeque<String>,
    /// The mail the latest turn was told, so what it sends can answer it.
    #[serde(default)]
    pub turn_mail: Vec<MailId>,
    /// Extra info added to the next turn without starting one.
    #[serde(default)]
    pub notes: Vec<String>,
    /// What the running turn was told, until the tool is known to have it.
    #[serde(default)]
    pub unsent: Option<crate::outbox::Unsent>,
    /// Mail `check_mail` handed to the running turn. Kept until the turn
    /// ends well, so a failed or cut turn does not lose it.
    #[serde(default)]
    pub reading: Vec<String>,
    /// Actions that are still to be carried out.
    #[serde(default)]
    pub outbox: crate::outbox::Outbox,
    /// A turn is running. Saved, unlike `busy`, so the next start of the app
    /// knows that closing it cut the turn.
    #[serde(default)]
    pub in_flight: bool,
    #[serde(skip)]
    pub busy: bool,
    #[serde(skip)]
    pub activity: String,
    /// When `activity` last came in from the stream, in seconds; 0 if never.
    #[serde(skip)]
    pub activity_at: u64,
    /// Last concrete tool stage this turn. Chat and step updates leave it alone.
    #[serde(skip)]
    pub stage: crate::stage::Stage,
    #[serde(skip)]
    pub turn_text: String,
    /// The message being written right now, shown while it streams in.
    #[serde(skip)]
    pub live: String,
    /// The tool calls of the running turn and their results; not saved.
    #[serde(skip)]
    pub rows: Vec<crate::stream::Row>,
    /// When the running turn started, in seconds.
    #[serde(skip)]
    pub turn_started: u64,
    /// When the running turn last sent anything, in seconds; not saved.
    #[serde(skip)]
    pub heard: u64,
    /// The user pressed Stop or cancelled its task. Nothing starts it again
    /// but a message from the user; see `resume::may_start`.
    #[serde(default)]
    pub stopped_by_user: bool,
    /// Messages the user chose to hold while the agent was busy. They are
    /// not mail: nothing sends them but the end of a good turn or the user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<Held>,
    /// A turn failed or the user stopped it: held messages wait for Resume.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_paused: bool,
    /// Its last turn ended without any action.
    #[serde(default)]
    pub silent: bool,
    #[serde(default)]
    pub resume: crate::resume::Resume,
    /// When its last turn ended, in seconds; 0 if unknown.
    #[serde(default)]
    pub turn_ended: u64,
    /// Why a worker stays after its pull request merged; empty otherwise.
    #[serde(default)]
    pub kept: String,
    /// The user pressed Remove card once while its folder had unpushed work.
    #[serde(skip)]
    pub remove_warned: bool,
    /// The next message the agent proposes; the empty box shows it as ghost
    /// text, in the thread it was made for. Cleared when the user sends or
    /// holds something, and when a new turn starts.
    #[serde(skip)]
    pub suggestion: Option<(Thread, String)>,
}

impl Agent {
    /// How many messages in the thread the user has not seen yet.
    pub fn unread(&self, project: &Project, thread: Thread) -> usize {
        self.unreads(project).get(&thread).copied().unwrap_or(0)
    }

    /// The unread count of every thread, from one pass over the chat.
    pub fn unreads(&self, project: &Project) -> HashMap<Thread, usize> {
        // Each message is read by its own thread's mark, so opening General
        // does not cover what is still filed under an open card.
        let homes = project.homes();
        let mut counts = HashMap::new();
        for e in &self.transcript {
            let seen = self.seen.get(&e.thread.key()).copied().unwrap_or(0);
            // An answer that was asked for again is not news twice.
            if e.id > seen && matches!(e.who, Who::Agent | Who::From(_)) && !e.replaced {
                *counts.entry(homes.of(e.thread)).or_insert(0) += 1;
            }
        }
        counts
    }

    /// The user has seen everything in the thread so far.
    pub fn mark_read(&mut self, thread: Thread) {
        self.seen.insert(thread.key(), self.last_entry);
    }

    pub fn set_spec(&mut self, spec: ModelSpec) {
        // A chat cannot move between tools, so a new tool starts fresh.
        if self.spec.provider != spec.provider {
            self.tool_changed = true;
            self.session = None;
            self.primed = false;
            self.chats.clear();
        }
        self.spec = spec;
    }

    pub fn new(id: AgentId, name: String, role: Role, spec: ModelSpec, cwd: PathBuf) -> Self {
        Self {
            id,
            name,
            role,
            spec,
            lead_override: false,
            tool_changed: false,
            block_next: false,
            cwd,
            session: None,
            primed: false,
            instructions: String::new(),
            ready: true,
            needs_user: false,
            error: String::new(),
            reported: false,
            transcript: Vec::new(),
            last_entry: 0,
            inbox: VecDeque::new(),
            turn_mail: Vec::new(),
            notes: Vec::new(),
            unsent: None,
            reading: Vec::new(),
            outbox: Default::default(),
            in_flight: false,
            seen: BTreeMap::new(),
            chats: BTreeMap::new(),
            decided: 0,
            pending_decisions: Vec::new(),
            goal_told: String::new(),
            edits_told: 0,
            goal_edited: false,
            removed_decisions: Vec::new(),
            reply_thread: Thread::General,
            turn_thread: Thread::General,
            cut_thread: Thread::General,
            turn_user_entry: None,
            turn_mark: 0,
            busy: false,
            activity: String::new(),
            activity_at: 0,
            stage: Default::default(),
            turn_text: String::new(),
            live: String::new(),
            rows: Vec::new(),
            turn_started: 0,
            heard: 0,
            stopped_by_user: false,
            held: Vec::new(),
            hold_paused: false,
            silent: false,
            resume: Default::default(),
            turn_ended: 0,
            kept: String::new(),
            remove_warned: false,
            suggestion: None,
        }
    }

    pub fn push(&mut self, who: Who, text: impl Into<String>) {
        // The counter is behind after loading data from before it was kept.
        let newest = self.transcript.last().map_or(0, |entry| entry.id);
        self.last_entry = self.last_entry.max(newest) + 1;
        self.transcript.push(Entry {
            id: self.last_entry,
            who,
            text: text.into(),
            at: now(),
            chips: Vec::new(),
            question: None,
            repo_line: None,
            report: None,
            mail: None,
            reply_to: None,
            thread: Thread::General,
            moved_to: None,
            replaced: false,
            changes: None,
        });
        // Keep the saved file small.
        if self.transcript.len() > 400 {
            self.transcript.drain(0..100);
        }
    }

    /// The ids of these inbox lines (`[from x] text`), oldest first. The id
    /// is on the chat entry that was written when the line was delivered.
    pub fn mail_ids<'a>(&self, lines: impl DoubleEndedIterator<Item = &'a String>) -> Vec<MailId> {
        let mut found = Vec::new();
        for line in lines.rev() {
            let Some((from, said)) = line
                .strip_prefix("[from ")
                .and_then(|rest| rest.split_once("] "))
            else {
                continue;
            };
            let who = sender(from);
            // The newest one not taken yet, so equal lines keep their own.
            let newest = |fits: &dyn Fn(&str) -> bool| {
                self.transcript.iter().rev().find_map(|entry| {
                    let id = entry.mail.filter(|id| !found.contains(id))?;
                    (entry.who == who && fits(&entry.text)).then_some(id)
                })
            };
            // A new task's line says more than its chat entry does.
            let id = newest(&|text| text == said)
                .or_else(|| newest(&|text| !text.is_empty() && said.ends_with(text)));
            found.extend(id);
        }
        found.reverse();
        found
    }

    /// The newest mail from `from` that the latest turn was told.
    pub fn heard_from(&self, from: &str) -> Option<MailId> {
        if self.turn_mail.is_empty() {
            return None;
        }
        let who = sender(from);
        // A lead reads questions first, so prompt order can differ from
        // arrival order. The transcript still has the newest message last.
        self.transcript.iter().rev().find_map(|entry| {
            let id = entry.mail?;
            (entry.who == who && self.turn_mail.contains(&id)).then_some(id)
        })
    }

    /// The mail a reply in this turn answers: the user's message, or the only
    /// one there was.
    pub fn answering(&self) -> Option<MailId> {
        self.heard_from("user").or(match self.turn_mail[..] {
            [only] => Some(only),
            _ => None,
        })
    }
}

/// Reads a transcript. Entries from older versions have no id: they get one
/// by their place, once, and keep it from the next save on.
fn numbered<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<Entry>, D::Error> {
    let mut entries = Vec::<Entry>::deserialize(from)?;
    let mut last = 0;
    for entry in &mut entries {
        if entry.id <= last {
            entry.id = last + 1;
        }
        last = entry.id;
    }
    Ok(entries)
}

/// Who wrote a message with this sender name.
pub(crate) fn sender(from: &str) -> Who {
    match from {
        "user" => Who::User,
        "system" => Who::System,
        other => Who::From(other.to_owned()),
    }
}

/// What a column means to the app's logic. Reminders, check-ins and "needs
/// your answer" look at the kind, never at a column's name.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Working,
    NeedsYou,
    InReview,
    Ready,
    /// Merged work, kept for a while. Hidden unless the user shows it.
    Shipped,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Working, Kind::InReview, Kind::NeedsYou, Kind::Ready];

    /// One line that says what a card in this column is waiting for.
    pub fn hint(self) -> &'static str {
        match self {
            Kind::Working => "An agent is writing the code",
            Kind::InReview => "Pull request is open; checks and review are running",
            Kind::NeedsYou => "Waiting for a decision from you",
            Kind::Ready => "All green; merge when you like",
            Kind::Shipped => "Merged pull requests show up here",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Kind::Working => "Building",
            Kind::NeedsYou => "Your call",
            Kind::InReview => "Checking",
            Kind::Ready => "Ready to ship",
            Kind::Shipped => "Shipped",
        }
    }
}

/// What GitHub says about a pull request. The board trusts this, not the agents.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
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
    pub fn placement(&self) -> (Kind, String, bool) {
        if self.state == "CLOSED" {
            return (Kind::NeedsYou, "PR closed".into(), false);
        }
        if self.checks_failed > 0 {
            return (Kind::NeedsYou, "CI failing".into(), true);
        }
        if self.review == "CHANGES_REQUESTED" {
            return (Kind::NeedsYou, "Changes requested".into(), true);
        }
        if self.mergeable == "CONFLICTING" {
            return (Kind::NeedsYou, "Merge conflict".into(), true);
        }
        if self.checks_passed < self.checks_total {
            let text = format!("{}/{} passed", self.checks_passed, self.checks_total);
            return (Kind::InReview, text, false);
        }
        if self.review == "REVIEW_REQUIRED" {
            return (Kind::InReview, "Awaiting review".into(), false);
        }
        (Kind::Ready, "Mergeable".into(), false)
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
    /// Saved under its old name, so data from earlier versions loads as is.
    #[serde(rename = "column")]
    pub kind: Kind,
    pub label: String,
    /// Unix seconds of the last column change.
    pub updated: u64,
    pub needs_user: bool,
    pub needs_label: String,
    /// The worker said it finished.
    pub done: bool,
    /// The worker reported its task done or sent its report. Kept for good:
    /// a new task gets a new card. None in data saved before this was kept.
    #[serde(default)]
    pub finished: Option<bool>,
    /// The last problem we already told the worker about, so we tell it once.
    pub last_alert: String,
    pub fix_attempts: u32,
    /// The pull request was merged. The card stays for the Shipped column.
    #[serde(default)]
    pub merged: bool,
    /// Unix seconds when it was merged; 0 in files from before this.
    #[serde(default)]
    pub merged_at: u64,
    /// Its folder was removed, so it closed itself. `merged` is set too, so it
    /// rests with the finished cards.
    #[serde(default)]
    pub closed: bool,
    /// Closing it cancelled its queued issue; opening it again undoes that.
    #[serde(default)]
    pub reopen_issue: bool,
    /// What the app's own reviewer said about its pull request.
    #[serde(default)]
    pub review: crate::review::Review,
    /// Events the lead and the orchestrator already heard about.
    #[serde(default)]
    pub told: Vec<String>,
    /// Time and tokens spent on the task.
    #[serde(default)]
    pub metrics: crate::metrics::Metrics,
    /// What the agents put on the card: steps and more.
    #[serde(default)]
    pub design: crate::card_design::Design,
    /// How a lead ended the task, and what happened to the card.
    #[serde(default)]
    pub marks: crate::card_tools::Marks,
}

impl Card {
    /// The worker's task is over: it said `done`, sent its report, or its
    /// lead ended it.
    pub fn is_finished(&self) -> bool {
        self.done || self.finished == Some(true) || self.marks.ended.is_some()
    }

    /// The popup starts a conversation only while the task is active.
    pub fn can_talk_about(&self) -> bool {
        !self.is_finished() && !self.is_over()
    }

    /// Off the board because the user put it away.
    pub fn is_archived(&self) -> bool {
        self.marks.archived && self.is_over()
    }

    /// Nothing more happens to it by itself: merged, or ended by its lead.
    pub fn is_over(&self) -> bool {
        self.merged || self.marks.ended.is_some()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Repo {
    pub name: String,
    pub path: PathBuf,
    /// Most workers this repo's team lead may have working at the same
    /// time. 0 means no fixed number: the lead decides.
    #[serde(default)]
    pub max_workers: usize,
    /// SHA-256 of the `.mcp.json` the user said yes to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_approved: Option<String>,
    /// File to SHA-256 of the `.claude` skills, commands and agents the user
    /// said yes to. Any difference (changed, added, removed) asks again.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub claude_approved: std::collections::BTreeMap<String, String>,
    /// The GitHub repo, `owner/name`, that every `gh` call for this repo is
    /// pinned to. Recorded by the app (from the remote the first time it saw
    /// the repo, or when it made the repo); never read from the repo's config
    /// again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
    /// Extra repo-relative folders to copy into a new worker folder (each must
    /// be git-ignored). `target` is added by the app when there is a
    /// `Cargo.toml`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seed_folders: Vec<String>,
    /// The user switched seeding new worker folders off for this repo.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub seed_off: bool,
    /// Also seed from other worker folders (the newest finished copy), not
    /// only from the main checkout. Off unless the user asks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub seed_from_workers: bool,
    /// The user allowed the app to keep its own build of main for this repo
    /// (see `managed_seed.rs`). Off until the consent box was accepted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub managed_seed: bool,
}

/// A column a lead asked the orchestrator for.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Suggested {
    pub lead: AgentId,
    pub name: String,
    /// The orchestrator has written to the lead since.
    pub answered: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Project {
    /// Tells this project from the others for as long as it exists, also
    /// when the ones before it are deleted. Not an index.
    #[serde(default = "fresh_key")]
    pub key: u64,
    pub name: String,
    pub repos: Vec<Repo>,
    pub agents: Vec<Agent>,
    pub cards: Vec<Card>,
    /// Model of the chief and the leads.
    pub chief_spec: ModelSpec,
    /// Models the leads may pick for workers. The first is the default.
    pub worker_specs: Vec<ModelSpec>,
    /// The model every reviewer uses. None: the cheapest worker model that
    /// is not the author's.
    #[serde(default)]
    pub reviewer_spec: Option<ModelSpec>,
    /// Let agents run any command without asking.
    pub full_access: bool,
    /// Workers get Sugento's server only, not their repo's `.mcp.json` too.
    /// The orchestrator and the leads never get anything else.
    #[serde(default)]
    pub sugento_tools_only: bool,
    /// Keep one Claude or Codex process open per agent instead of starting one for
    /// every message (#111). On unless the user turned it off.
    #[serde(default = "default_live")]
    pub live_session: bool,
    pub next_id: u64,
    /// The last mail id given out. Not `next_id`, which numbers the cards.
    #[serde(default)]
    pub last_mail: MailId,
    /// How many agents may run at the same time, to protect usage limits.
    #[serde(default = "default_parallel")]
    pub max_running: usize,
    /// How often a worker is asked to fix its own pull request before the
    /// card goes to "Your call".
    #[serde(default = "default_fix_tries")]
    pub max_fix: u32,
    /// Minutes between the orchestrator's checks on the leads. 0 is off.
    #[serde(default = "crate::heartbeat::default_chief_minutes")]
    pub chief_check_minutes: u32,
    /// Minutes between progress reports to the user in Autopilot. 0 is off.
    #[serde(default = "crate::digest::default_report_minutes")]
    pub report_minutes: u32,
    /// Minutes between a lead's checks on its workers. 0 is off.
    #[serde(default = "crate::heartbeat::default_lead_minutes")]
    pub lead_check_minutes: u32,
    /// Quiet minutes before a worker is nudged, and before each step up of
    /// a lost worker (lead, orchestrator, user).
    #[serde(default = "crate::resume::default_quiet_minutes")]
    pub quiet_minutes: u32,
    /// The board's columns, in board order. Empty until a new project's
    /// columns are set up. Saved as `lanes`, as earlier versions did.
    #[serde(rename = "lanes", default = "default_columns")]
    pub columns: Vec<BoardColumn>,
    /// Invalid first `set_columns` in a row, on a board that has none.
    #[serde(default)]
    pub bad_column_sets: u8,
    /// A copy of the user's answer, for the instructions and name checks.
    #[serde(default)]
    pub profile: Profile,
    /// The highest column id ever used. An id is never used twice, or a card
    /// that still names a removed column would jump into a new one.
    #[serde(default)]
    pub last_column_id: u64,
    /// The user ordered the columns by hand: `set_columns` keeps that order.
    #[serde(default)]
    pub user_order: bool,
    /// The columns the leads asked for.
    #[serde(default)]
    pub suggested: Vec<Suggested>,
    /// How long cards usually stay in each column.
    #[serde(default)]
    pub column_time: crate::column_time::Watch,
    /// Who makes the decisions: the user, or the agents themselves.
    #[serde(default)]
    pub mode: Mode,
    /// The tasks the leads planned, in the order they should start.
    #[serde(default)]
    pub queue: Vec<crate::queue::Item>,
    /// Cards whose talk is shown in General, as it was before a closed
    /// card's thread was archived (#497): the ones already over when this
    /// version first loaded the project. `None` in data from before that,
    /// where every card that is over is one, until `keep_old_talk` fills it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub talk_in_general: Option<BTreeSet<u64>>,
    /// The open cards as last seen, so a card that closes is noticed once:
    /// its thread is archived with one quiet line in General.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub open_threads: BTreeSet<u64>,
    /// One line for each decision made in a card thread, so the other
    /// threads know it. Newest last; see `thread_brief`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<String>,
    /// How many decisions were ever written, also the ones that fell off the
    /// list: a chat that saw this many has heard every decision.
    #[serde(default)]
    pub decided: u64,
    /// What the project is for, in one or two lines. Every thread is told
    /// it; the orchestrator sets it and the user can edit it in Settings.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub goal: String,
    /// How many times the user edited the decisions in Settings: a chat
    /// told an older list is told the whole list again.
    #[serde(default)]
    pub brief_edits: u64,
}

/// A number no other project has: counted up from the start time.
pub fn fresh_key() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |t| t.as_nanos() as u64);
    NEXT.fetch_max(now, Ordering::SeqCst);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    AskMe,
    Autopilot,
}

/// Who the board is written for, which decides the words on it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Profile {
    /// The orchestrator judges from how the user writes.
    #[default]
    Auto,
    Developer,
    NotCoder,
}

/// One column of a project's board. The saved names `title` and `column`
/// are the ones earlier versions wrote, so old data loads unchanged.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BoardColumn {
    /// Unique in its project. 0 in data from earlier versions, until
    /// `ensure_columns` gives it one.
    #[serde(default)]
    pub id: u64,
    #[serde(rename = "title")]
    pub name: String,
    /// One line that says what a card here is waiting for.
    #[serde(default)]
    pub meaning: String,
    #[serde(rename = "column")]
    pub kind: Kind,
    pub shown: bool,
    /// The user collapsed it (`true`) or opened it again (`false`). `None`:
    /// it collapses by itself when empty and the columns do not fit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folded: Option<bool>,
    /// The user added, renamed or hid it by hand: `set_columns` keeps it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_user: bool,
}

/// The columns every project had before they became its own data, and the
/// hidden one for merged work.
pub fn default_columns() -> Vec<BoardColumn> {
    let column = |id, kind: Kind, shown| BoardColumn {
        id,
        name: kind.title().to_owned(),
        meaning: kind.hint().to_owned(),
        kind,
        shown,
        folded: None,
        by_user: false,
    };
    vec![
        column(1, Kind::Working, true),
        column(2, Kind::InReview, true),
        column(3, Kind::NeedsYou, true),
        column(4, Kind::Ready, true),
        column(5, Kind::Shipped, false),
    ]
}

fn default_live() -> bool {
    true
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

    pub fn new_mail(&mut self) -> MailId {
        self.last_mail += 1;
        self.last_mail
    }

    pub fn agent(&self, id: AgentId) -> Option<&Agent> {
        self.agents.iter().find(|a| a.id == id)
    }

    pub fn agent_mut(&mut self, id: AgentId) -> Option<&mut Agent> {
        self.agents.iter_mut().find(|a| a.id == id)
    }

    /// The thread a message is shown in: its card's, while the card is open
    /// and after it closed (archived); General when the card is gone, or
    /// was already over in data from before threads were archived. Every
    /// message has one home.
    pub fn home(&self, thread: Thread) -> Thread {
        self.homes().of(thread)
    }

    /// The cards with a thread of their own, kept once so many messages can
    /// be placed without looking at every card each time.
    pub fn homes(&self) -> Homes {
        #[cfg(test)]
        HOMES_BUILT.with(|n| n.set(n.get() + 1));
        Homes(
            self.cards
                .iter()
                .filter(|c| !c.is_over() || self.archives(c.id))
                .map(|c| c.id)
                .collect(),
        )
    }

    /// The thread of this card is kept when the card is over. Not for cards
    /// that were over before this version: their talk stays in General.
    fn archives(&self, card: u64) -> bool {
        self.talk_in_general
            .as_ref()
            .is_some_and(|old| !old.contains(&card))
    }

    /// The card's thread is archived: the card is over and its talk stays in
    /// its own thread, out of the thread list.
    pub fn is_archived_thread(&self, card: u64) -> bool {
        self.cards
            .iter()
            .any(|c| c.id == card && c.is_over() && self.archives(c.id))
    }

    /// Old data: the cards over now keep their talk in General, where it
    /// was shown. Cards that close from now on are archived.
    pub fn keep_old_talk(&mut self) {
        if self.talk_in_general.is_none() {
            let over = self.cards.iter().filter(|c| c.is_over()).map(|c| c.id);
            self.talk_in_general = Some(over.collect());
            self.open_threads = self
                .cards
                .iter()
                .filter(|c| !c.is_over())
                .map(|c| c.id)
                .collect();
        }
    }

    /// Archives the thread of each card that closed since the last look:
    /// General gets one quiet line that opens it (when it has talk), and the
    /// orchestrator's chat for it is dropped. A card that opens again gets
    /// its thread back in the list.
    pub fn archive_threads(&mut self) {
        let open: BTreeSet<u64> = self
            .cards
            .iter()
            .filter(|c| !c.is_over())
            .map(|c| c.id)
            .collect();
        for agent in &mut self.agents {
            agent.chats.retain(|card, _| open.contains(card));
        }
        if let Some(old) = &mut self.talk_in_general {
            // Opened again: closing it later archives it.
            old.retain(|card| !open.contains(card));
        }
        let closed: Vec<u64> = self.open_threads.difference(&open).copied().collect();
        self.open_threads = open;
        let Some(chief) = self.chief().map(|a| a.id) else {
            return;
        };
        for card in closed {
            let Some(found) = self.cards.iter().find(|c| c.id == card) else {
                continue;
            };
            if !self.archives(card) {
                continue;
            }
            let thread = Thread::Card(card);
            let talked = self
                .agent(chief)
                .is_some_and(|a| a.transcript.iter().any(|e| e.thread == thread));
            if !talked {
                continue;
            }
            let line = crate::words::thread_closed(&crate::card_design::clean(&found.title), found);
            let Some(agent) = self.agent_mut(chief) else {
                return;
            };
            agent.push(Who::System, line);
            if let Some(line) = agent.transcript.last_mut() {
                line.moved_to = Some(card);
            }
        }
    }

    /// The open card a text is about: "card #12" (not inside another word,
    /// and the whole number), else a text that starts with the card's title
    /// (the longest; two of the same length name nothing). A title in the
    /// middle of a text is a passing mention and names nothing.
    pub fn card_named(&self, text: &str) -> Option<u64> {
        let lower = text.to_lowercase();
        let open = || self.cards.iter().filter(|c| !c.is_over());
        let by_number = lower.match_indices("card #").find_map(|(at, tag)| {
            if lower[..at]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
            {
                return None;
            }
            let digits: String = lower[at + tag.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            let id: u64 = digits.parse().ok()?;
            open().find(|c| c.id == id).map(|c| c.id)
        });
        by_number.or_else(|| {
            let named: Vec<(usize, u64)> = open()
                .map(|c| (c.title.to_lowercase(), c.id))
                .filter(|(t, _)| t.chars().count() >= 6 && starts_with_words(&lower, t))
                .map(|(t, id)| (t.chars().count(), id))
                .collect();
            let longest = named.iter().map(|n| n.0).max()?;
            let mut best = named.iter().filter(|n| n.0 == longest);
            match (best.next(), best.next()) {
                (Some(&(_, id)), None) => Some(id),
                _ => None,
            }
        })
    }

    /// The open card an `@` mention names: "@" right before its whole title
    /// (case does not matter). The longest title wins; two of the same
    /// length name nothing.
    pub fn mentioned(&self, text: &str) -> Option<u64> {
        let lower = text.to_lowercase();
        let mut best: Vec<(usize, u64)> = Vec::new();
        for card in self.cards.iter().filter(|c| !c.is_over()) {
            let title = crate::card_design::clean(&card.title).to_lowercase();
            if title.is_empty() {
                continue;
            }
            let found = lower.match_indices(&title).any(|(at, found)| {
                let after = lower[at + found.len()..].chars().next();
                lower[..at].ends_with('@')
                    && !lower[..at - 1]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_alphanumeric)
                    && !after.is_some_and(char::is_alphanumeric)
            });
            if found {
                best.push((title.chars().count(), card.id));
            }
        }
        let longest = best.iter().map(|b| b.0).max()?;
        let mut top = best.iter().filter(|b| b.0 == longest);
        match (top.next(), top.next()) {
            (Some(&(_, id)), None) => Some(id),
            _ => None,
        }
    }

    /// Up to `limit` open cards whose title has the words of `typed` in it,
    /// for the `@` picker.
    pub fn cards_matching(&self, typed: &str, limit: usize) -> Vec<(u64, String)> {
        let typed = typed.trim().to_lowercase();
        self.cards
            .iter()
            .filter(|c| !c.is_over())
            .map(|c| (c.id, crate::card_design::clean(&c.title)))
            .filter(|(_, title)| title.to_lowercase().contains(&typed))
            .take(limit)
            .collect()
    }

    /// Moves the talk that starts at the chat entry `from` (a message and what
    /// follows it, up to the next message of the user) into the thread of an
    /// open card, and leaves one quiet line in General that opens it. What
    /// the orchestrator says next in this turn goes there too.
    pub fn move_talk(&mut self, chief: AgentId, from: u64, card: u64) -> Result<(), String> {
        if !self.cards.iter().any(|c| c.id == card && !c.is_over()) {
            return Err(format!("Card {card} is not open."));
        }
        let thread = Thread::Card(card);
        let homes = self.homes();
        let card_unread = self
            .agent(chief)
            .filter(|a| a.role == Role::Chief)
            .map(|a| a.unread(self, thread))
            .ok_or("Only the orchestrator's chat has threads.")?;
        let agent = self.agent_mut(chief).ok_or("Unknown agent.")?;
        let start = agent
            .transcript
            .iter()
            .position(|e| e.id == from)
            .ok_or("That message is gone.")?;
        if homes.of(agent.transcript[start].thread) == thread {
            return Err(format!("It is already in the thread of card {card}."));
        }
        // The exchange ends where the next message of the user starts or
        // other mail arrives; mail and the quiet lines stay where they are.
        let end = agent.transcript[start + 1..]
            .iter()
            .position(|e| e.who == Who::User || matches!(e.who, Who::From(_)) || e.mail.is_some())
            .map_or(agent.transcript.len(), |n| start + 1 + n);
        // Words the user already read in General stay read in the card's
        // thread, unless that thread has unread words of its own.
        let general_seen = agent.seen.get(&0).copied().unwrap_or(0);
        let mut last_read = 0;
        for entry in &mut agent.transcript[start..end] {
            let moves = entry.thread == Thread::General
                && matches!(entry.who, Who::User | Who::Agent | Who::Tool);
            if moves {
                if entry.id <= general_seen {
                    last_read = entry.id;
                }
                entry.thread = thread;
            }
        }
        if last_read > 0 && card_unread == 0 {
            let mark = agent.seen.entry(card).or_insert(0);
            *mark = (*mark).max(last_read);
        }
        // What the turn still says goes there too.
        if agent.busy && agent.turn_user_entry == Some(from) {
            agent.reply_thread = thread;
            agent.turn_thread = thread;
        }
        self.continued_line(chief, card);
        Ok(())
    }

    /// The quiet line in General that opens the thread of a card.
    pub fn continued_line(&mut self, chief: AgentId, card: u64) {
        let Some(title) = self
            .cards
            .iter()
            .find(|c| c.id == card)
            .map(|c| c.title.clone())
        else {
            return;
        };
        let title: String = crate::card_design::clean(&title).chars().take(80).collect();
        let Some(agent) = self.agent_mut(chief) else {
            return;
        };
        agent.push(Who::System, format!("Continued in: {title} ->"));
        if let Some(line) = agent.transcript.last_mut() {
            line.moved_to = Some(card);
        }
    }

    /// The user has seen the thread of the orchestrator's chat. For General
    /// that includes the talk of deleted cards (and of cards over before
    /// threads were archived), which moved there; talk
    /// of cards that are still open stays as it was.
    pub fn mark_read(&mut self, thread: Thread) {
        let Some(at) = self.agents.iter().position(|a| a.role == Role::Chief) else {
            return;
        };
        let homes = self.homes();
        let moved: Vec<Thread> = self.agents[at]
            .transcript
            .iter()
            .map(|e| e.thread)
            .filter(|t| *t != thread && homes.of(*t) == thread)
            .collect();
        let chief = &mut self.agents[at];
        // Visiting a quiet card must leave no saved thread behind.
        if thread == Thread::General || chief.transcript.iter().any(|e| e.thread == thread) {
            chief.mark_read(thread);
        }
        for thread in moved {
            chief.mark_read(thread);
        }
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

    /// Whether the board shows this column. Closed and ended cards rest in
    /// Shipped, so it shows while there is one, or they would be out of sight.
    pub fn shows(&self, lane: &BoardColumn) -> bool {
        // A card a lead put in a hidden column must not vanish.
        let rests = |c: &Card| {
            (c.closed || c.marks.ended.is_some() || c.marks.placed.is_some())
                && self.column_for(c).is_some_and(|at| at.id == lane.id)
        };
        // With every column of its kind hidden, a card still needs a place.
        // Merged cards stay out of sight until they close.
        let homeless = |c: &Card| {
            lane.kind != Kind::Shipped && self.column_for(c).is_some_and(|at| at.id == lane.id)
        };
        lane.shown || self.cards.iter().any(|c| rests(c) || homeless(c))
    }

    /// The column a card sits in: where its lead put it, else the first one
    /// of its kind.
    pub fn column_for(&self, card: &Card) -> Option<&BoardColumn> {
        let marks = &card.marks;
        let ended = marks.ended.as_ref().map(|ended| ended.column);
        let chosen = ended.or(marks.placed.map(|placed| placed.column));
        let shown = || self.columns.iter().find(|c| c.kind == card.kind && c.shown);
        chosen
            .and_then(|id| self.column(id))
            .or_else(shown)
            .or_else(|| self.column_of(card.kind))
    }

    pub fn column(&self, id: u64) -> Option<&BoardColumn> {
        self.columns.iter().find(|column| column.id == id)
    }

    /// A worker whose task its lead ended.
    pub fn ended(&self, agent: &Agent) -> bool {
        let Role::Worker { card, .. } = agent.role else {
            return false;
        };
        self.cards
            .iter()
            .any(|c| c.id == card && c.marks.ended.is_some())
    }

    /// A worker whose card ended, closed or merged: held messages are moot.
    pub fn task_over(&self, agent: &Agent) -> bool {
        let Role::Worker { card, .. } = agent.role else {
            return false;
        };
        self.ended(agent)
            || self.archived(agent)
            || self.cards.iter().any(|c| c.id == card && c.merged)
    }

    /// A worker whose card closed itself. It keeps its chat but runs nothing.
    pub fn archived(&self, agent: &Agent) -> bool {
        let Role::Worker { card, .. } = agent.role else {
            return false;
        };
        self.cards.iter().any(|c| c.id == card && c.closed)
    }

    /// A worker whose task ended and that the user has not written to: it
    /// runs nothing and holds no slot.
    pub fn rests(&self, agent: &Agent) -> bool {
        self.ended(agent) && !agent.inbox.iter().any(|m| m.starts_with("[from user]"))
    }

    /// Puts a message in an agent's inbox. Its next turn starts when it is free.
    pub fn deliver(&mut self, to: AgentId, from: &str, text: &str) {
        self.deliver_reply(to, from, text, None);
    }

    /// Like `deliver`, for mail that answers an earlier one.
    pub fn deliver_reply(&mut self, to: AgentId, from: &str, text: &str, reply_to: Option<MailId>) {
        self.deliver_as(to, from, text, reply_to, true);
        if from == "user" {
            self.order_lead_mail(to);
        }
    }

    /// Like `deliver_reply`, for news that needs no turn: it shows in the
    /// agent's chat and is read with its next turn, but starts none.
    pub fn deliver_quiet(&mut self, to: AgentId, from: &str, text: &str, reply_to: Option<MailId>) {
        self.deliver_as(to, from, text, reply_to, false);
    }

    /// Like `deliver_reply`, for a worker's question to a lead: it goes
    /// ahead of the other waiting mail (behind the user's messages and
    /// earlier questions), so the lead reads it first when its step ends,
    /// even when that step could not be cut.
    pub fn deliver_question(
        &mut self,
        to: AgentId,
        from: &str,
        text: &str,
        reply_to: Option<MailId>,
    ) {
        self.deliver_reply(to, from, text, reply_to);
        self.order_lead_mail(to);
    }

    pub fn order_lead_mail(&mut self, to: AgentId) {
        let Some(index) = self.agents.iter().position(|a| a.id == to) else {
            return;
        };
        let agent = &mut self.agents[index];
        if !matches!(agent.role, Role::Lead { .. }) || agent.inbox.len() < 2 {
            return;
        }
        let mut inbox = std::mem::take(&mut agent.inbox);
        crate::route::order_mail(inbox.make_contiguous(), |line| self.worker_asks(line));
        self.agents[index].inbox = inbox;
    }

    /// Is this inbox line a question from one of this project's workers?
    pub fn worker_asks(&self, line: &str) -> bool {
        crate::route::asks(line, |name| {
            self.agents
                .iter()
                .any(|a| a.name == name && matches!(a.role, Role::Worker { .. }))
        })
    }

    fn deliver_as(
        &mut self,
        to: AgentId,
        from: &str,
        text: &str,
        reply_to: Option<MailId>,
        wake: bool,
    ) {
        let id = self.new_mail();
        if let Some(agent) = self.agent_mut(to) {
            let line = format!("[from {from}] {text}");
            if wake {
                agent.inbox.push_back(line);
            } else {
                agent.notes.push(line);
            }
            agent.push(sender(from), text);
            if let Some(entry) = agent.transcript.last_mut() {
                entry.mail = Some(id);
                entry.reply_to = reply_to;
            }
        }
    }

    /// The column a card of this kind sits in: the first one of that kind.
    pub fn column_of(&self, kind: Kind) -> Option<&BoardColumn> {
        self.columns.iter().find(|column| column.kind == kind)
    }

    /// The name of that column.
    pub fn column_title(&self, kind: Kind) -> String {
        self.column_of(kind)
            .map(|column| column.name.clone())
            .unwrap_or_else(|| kind.title().to_owned())
    }

    /// Keeps the counter above every id in use.
    pub fn remember_column_ids(&mut self) {
        let used = self.columns.iter().map(|c| c.id).max().unwrap_or(0);
        self.last_column_id = self.last_column_id.max(used);
    }

    /// An id no column of this project has had.
    pub fn new_column_id(&mut self) -> u64 {
        self.remember_column_ids();
        self.last_column_id += 1;
        self.last_column_id
    }

    /// Repairs the columns after loading: gives each an id and a meaning,
    /// and makes sure every kind has one. A project with no columns at all
    /// has not set them up yet and stays empty.
    pub fn ensure_columns(&mut self) {
        if self.columns.is_empty() {
            return;
        }
        let mut ids = Vec::new();
        let mut kinds = Vec::new();
        self.columns.retain(|column| {
            // Without an id the data is old, which had one column per kind.
            let keep = match column.id {
                0 => !kinds.contains(&column.kind),
                id => !ids.contains(&id),
            };
            ids.push(column.id);
            kinds.push(column.kind);
            keep
        });
        for column in default_columns() {
            if self.column_of(column.kind).is_none() {
                self.columns.push(BoardColumn { id: 0, ..column });
            }
        }
        self.remember_column_ids();
        for column in &mut self.columns {
            if column.id == 0 {
                self.last_column_id += 1;
                column.id = self.last_column_id;
            }
            if column.meaning.is_empty() {
                column.meaning = column.kind.hint().to_owned();
            }
        }
        if !self.columns.iter().any(|column| column.shown) {
            self.columns[0].shown = true;
        }
    }

    /// Works out the column and footer text of every card.
    pub fn refresh_cards(&mut self) {
        status::clear_stale(self);
        for index in 0..self.cards.len() {
            let card = &self.cards[index];
            let (column, label) = if let Some(ended) = &card.marks.ended {
                let note = &card.marks.folder;
                let label = if note.is_empty() {
                    ended.summary.clone()
                } else {
                    format!("{} ({note})", ended.summary)
                };
                (Kind::Shipped, label)
            } else if !card.closed
                && (card.merged || card.pr.as_ref().is_some_and(|pr| pr.state == "MERGED"))
            {
                // A merged pull request ships its card at once. A kept
                // folder is only a note on it.
                let kept = self
                    .agent(card.worker)
                    .map_or("", |worker| worker.kept.as_str());
                let note = if card.marks.folder.is_empty() {
                    kept
                } else {
                    &card.marks.folder
                };
                let label = if note.is_empty() {
                    "Merged".to_owned()
                } else {
                    format!("Merged ({note})")
                };
                (Kind::Shipped, label)
            } else {
                let state = status::of_card(self, card);
                // The card adds the "last activity" time itself.
                let label = match &state {
                    status::State::Working { step, .. } => step.clone(),
                    other => other.text(crate::resume::local_offset()),
                };
                // A running worker's card follows the stage of its work:
                // opening the pull request, waiting for CI, ready to merge.
                let kind = if matches!(state, status::State::Working { .. })
                    && let Some(worker) = self.agent(card.worker).filter(|w| w.busy)
                {
                    crate::stage::column(worker.stage, card).unwrap_or(state.kind())
                } else {
                    state.kind()
                };
                (kind, label)
            };
            // A plain line from the app wins over the state's words.
            let worker = self
                .agent(card.worker)
                .filter(|_| card.marks.ended.is_none());
            let line = worker.and_then(|worker| {
                if worker.remove_warned {
                    Some("Unpushed work: Remove card again to remove it".to_owned())
                } else {
                    let idle = !worker.busy && !worker.kept.is_empty();
                    idle.then(|| worker.kept.clone())
                }
            });
            let label = line.unwrap_or(label);
            // A lead's move holds until the state changes to another kind.
            let placed = card.marks.placed.filter(|placed| {
                self.column(placed.column)
                    .is_some_and(|at| column == placed.over || column == at.kind)
            });
            let at = |card: &Card| self.column_for(card).map(|c| (c.id, c.name.clone()));
            let before = at(&self.cards[index]);
            let card = &mut self.cards[index];
            // Waiting for the pull request must not restart its own clock:
            // not when it ends in Done, and not on the way back.
            let waiting =
                |column| matches!(column, Kind::InReview | Kind::Ready) && card.pr.is_none();
            if column != card.kind && !(waiting(column) && waiting(card.kind)) {
                card.updated = now();
            }
            card.kind = column;
            card.label = label;
            card.marks.placed = placed;
            // The app's own moves go into the history too. Ending a card
            // writes its own line.
            let card = &self.cards[index];
            let moved = self.column_for(card).filter(|to| {
                card.marks.ended.is_none() && before.as_ref().is_some_and(|from| from.0 != to.id)
            });
            if let Some(name) = moved.map(|to| to.name.clone()) {
                card_tools::record(
                    &mut self.cards[index],
                    format!("moved to {name} by the app"),
                );
            }
        }
        crate::metrics::observe(self, now());
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct State {
    pub projects: Vec<Project>,
    pub current: Option<usize>,
    /// Zoom of the whole window.
    #[serde(default = "default_scale")]
    pub scale: f32,
    /// Width of the project list on the left.
    #[serde(default = "default_sidebar")]
    pub sidebar: f32,
    /// Zoom of the map and the boards only.
    #[serde(default = "default_scale")]
    pub board_zoom: f32,
    /// False when the project list on the left is tucked away.
    #[serde(default = "yes")]
    pub sidebar_open: bool,
    /// False when the chat on the right is tucked away.
    #[serde(default = "yes")]
    pub chat_open: bool,
    /// True to read the tools' sign-in files and show how full each
    /// subscription is.
    #[serde(default = "yes")]
    pub show_usage: bool,
    /// Show the chat as it was before the rebuild. Kept for one release.
    #[serde(default)]
    pub old_chat: bool,
    /// False to hide the map with the orchestrator and team leads and
    /// show only the boards.
    #[serde(default = "yes")]
    pub show_map: bool,
    /// Width of the chat on the right.
    #[serde(default = "default_chat")]
    pub chat: f32,
    /// True to move things on the board at once, without animation.
    #[serde(default)]
    pub reduce_motion: bool,
    /// The user's answer to "developer or not"; `None` until asked.
    #[serde(default)]
    pub profile: Option<Profile>,
    /// Unix seconds of the user's last input. 0 in files from before this.
    #[serde(default)]
    pub last_active: u64,
    /// Set once live sessions were switched on for everyone (#318). v0.11.10
    /// saved `live_session: false` for every project, set by hand or not, so
    /// the first start of the version that makes them the default turns them
    /// on once; after that an explicit OFF is kept. Files from before this
    /// have no marker.
    #[serde(default)]
    pub live_default_applied: bool,
    /// Only for this run: the flip just happened for at least one project,
    /// so the app says so once.
    #[serde(skip)]
    pub live_flip_said: bool,
    /// Outside access (#130): the user's own tools may reach Sugento
    /// through a second MCP endpoint. Off unless the user turns it on. Its
    /// token is not here: it is in a file only the user can read.
    #[serde(default)]
    pub outside_access: bool,
    /// The port outside access had last, so the address the user pasted
    /// into their tools still works after a restart. 0 until it first runs.
    #[serde(default)]
    pub outside_port: u16,
}

impl State {
    /// The one-time switch to live sessions. Sets the marker either way.
    pub fn apply_live_default(&mut self) {
        if self.live_default_applied {
            return;
        }
        self.live_default_applied = true;
        self.live_flip_said = !self.projects.is_empty();
        for project in &mut self.projects {
            project.live_session = true;
        }
    }
}

fn default_sidebar() -> f32 {
    232.0
}

fn default_chat() -> f32 {
    372.0
}

impl Default for State {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            current: None,
            scale: 1.0,
            board_zoom: 1.0,
            sidebar_open: true,
            chat_open: true,
            show_usage: true,
            old_chat: false,
            show_map: true,
            sidebar: default_sidebar(),
            chat: default_chat(),
            reduce_motion: false,
            profile: None,
            last_active: 0,
            // A fresh install starts with live sessions on: nothing to flip.
            live_default_applied: true,
            live_flip_said: false,
            outside_access: false,
            outside_port: 0,
        }
    }
}

/// Seconds a finished card may wait for its pull request to show up.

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

#[cfg(test)]
mod mail_tests {
    use super::*;

    fn two_agents() -> (Project, AgentId, AgentId) {
        let mut project = crate::demo::state().projects.remove(0);
        for agent in &mut project.agents {
            agent.inbox.clear();
            agent.transcript.clear();
        }
        let lead = project.lead_of(0).unwrap().id;
        let chief = project.chief().unwrap().id;
        (project, chief, lead)
    }

    #[test]
    fn mail_gets_ids_that_stay_unique_after_a_save() {
        let (mut project, chief, lead) = two_agents();
        project.deliver(lead, "chief", "ok");
        project.deliver(lead, "chief", "ok");
        project.deliver(chief, "user", "go");
        let saved = serde_json::to_string(&project).unwrap();
        let mut project: Project = serde_json::from_str(&saved).unwrap();
        project.deliver_reply(chief, "lead:web", "done", Some(1));
        let ids = |agent: AgentId| {
            let entries = &project.agent(agent).unwrap().transcript;
            entries.iter().map(|e| e.mail).collect::<Vec<_>>()
        };
        assert_eq!(ids(lead), [Some(1), Some(2)]);
        assert_eq!(ids(chief), [Some(3), Some(4)]);
        let chief = project.agent(chief).unwrap();
        assert_eq!(chief.transcript[1].reply_to, Some(1));
        let lead = project.agent(lead).unwrap();
        assert_eq!(lead.mail_ids(lead.inbox.iter()), [1, 2]);
    }

    #[test]
    fn a_lead_reads_user_mail_then_questions_but_replies_to_the_latest_message() {
        let (mut project, _, lead) = two_agents();
        let worker = project.cards[0].worker;
        let name = project.agent(worker).unwrap().name.clone();
        project.deliver(lead, &name, "Build started.");
        project.deliver_question(lead, &name, "Which branch?", None);
        let question = project.last_mail;
        project.deliver(lead, "user", "Check the build.");
        let agent = project.agent_mut(lead).unwrap();
        assert!(agent.inbox[0].starts_with("[from user]"));
        assert!(agent.inbox[1].ends_with("Which branch?"));
        assert!(agent.inbox[2].ends_with("Build started."));
        agent.turn_mail = agent.mail_ids(agent.inbox.iter());
        assert_eq!(agent.heard_from(&name), Some(question));
    }

    #[test]
    fn a_new_task_line_finds_its_shorter_entry() {
        let (mut project, _, lead) = two_agents();
        let agent = project.agent_mut(lead).unwrap();
        agent.push(Who::From("chief".to_owned()), "Page\n\nBuild it");
        agent.transcript[0].mail = Some(7);
        let line = "[from chief] Your task (issue #1): Page\n\nBuild it".to_owned();
        assert_eq!(agent.mail_ids([line].iter()), [7]);
    }

    #[test]
    fn an_old_entry_is_in_the_general_thread_and_stays_small() {
        let old: Entry = serde_json::from_str(r#"{"who":"User","text":"hi","at":1}"#).unwrap();
        assert_eq!((old.mail, old.reply_to), (None, None));
        assert_eq!(old.thread, Thread::General);
        let saved = serde_json::to_string(&old).unwrap();
        assert!(!saved.contains("thread") && !saved.contains("mail"));
        let card = Entry {
            thread: Thread::Card(4),
            ..old
        };
        let saved = serde_json::to_string(&card).unwrap();
        let loaded: Entry = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded.thread, Thread::Card(4));
    }

    #[test]
    fn a_state_saved_before_threads_and_the_continued_line_still_loads() {
        let old = r#"{"who":"System","text":"Continued","at":1}"#;
        let loaded: Entry = serde_json::from_str(old).unwrap();
        assert_eq!(loaded.moved_to, None);
        assert!(!serde_json::to_string(&loaded).unwrap().contains("moved_to"));
        let line = Entry {
            moved_to: Some(7),
            ..loaded
        };
        let back: Entry = serde_json::from_str(&serde_json::to_string(&line).unwrap()).unwrap();
        assert_eq!(back.moved_to, Some(7));
    }

    #[test]
    fn a_saved_lead_only_overrides_the_model_when_explicitly_selected() {
        let (mut project, _, lead) = two_agents();
        let agent = project.agent_mut(lead).unwrap();
        agent.lead_override = true;
        let mut saved = serde_json::to_value(agent).unwrap();
        assert!(
            serde_json::from_value::<Agent>(saved.clone())
                .unwrap()
                .lead_override
        );
        saved.as_object_mut().unwrap().remove("lead_override");
        assert!(
            !serde_json::from_value::<Agent>(saved)
                .unwrap()
                .lead_override
        );
    }

    #[test]
    fn entry_ids_stay_when_saved_and_when_old_entries_are_dropped() {
        let (mut project, _, lead) = two_agents();
        let agent = project.agent_mut(lead).unwrap();
        for _ in 0..401 {
            agent.push(Who::Tool, "Reading a");
        }
        let ids = |agent: &Agent| agent.transcript.iter().map(|e| e.id).collect::<Vec<_>>();
        let before = ids(agent);
        assert_eq!((before[0], before.len()), (101, 301));
        let saved = serde_json::to_string(agent).unwrap();
        let mut loaded: Agent = serde_json::from_str(&saved).unwrap();
        assert_eq!(ids(&loaded), before);
        loaded.push(Who::User, "hi");
        assert_eq!(loaded.transcript.last().unwrap().id, 402);
    }

    #[test]
    fn entries_of_old_files_get_ids_on_load() {
        for old in [
            include_str!("testdata/state-0.10.13.json"),
            include_str!("testdata/state-0.11.1.json"),
        ] {
            let mut state: State = serde_json::from_str(old).expect("old data loads");
            for agent in &mut state.projects[0].agents {
                let ids: Vec<u64> = agent.transcript.iter().map(|e| e.id).collect();
                assert_eq!(ids, (1..=ids.len() as u64).collect::<Vec<_>>());
                agent.push(Who::User, "hi");
                assert_eq!(agent.last_entry, ids.len() as u64 + 1);
            }
        }
    }

    #[test]
    fn old_saved_files_load_with_no_ids() {
        for old in [
            include_str!("testdata/state-0.10.13.json"),
            include_str!("testdata/state-0.11.1.json"),
        ] {
            let state: State = serde_json::from_str(old).expect("old data loads");
            let project = &state.projects[0];
            assert_eq!(project.last_mail, 0);
            for agent in &project.agents {
                assert!(agent.turn_mail.is_empty());
                assert!(agent.mail_ids(agent.inbox.iter()).is_empty());
                assert!(agent.transcript.iter().all(|e| e.mail.is_none()
                    && e.reply_to.is_none()
                    && e.changes.is_none()
                    && e.thread == Thread::General));
            }
        }
    }
}

#[cfg(test)]
pub(super) mod lane_tests {
    use super::*;

    pub(super) fn project(columns: Vec<BoardColumn>) -> Project {
        Project {
            key: fresh_key(),
            name: "p".to_owned(),
            repos: Vec::new(),
            agents: Vec::new(),
            cards: Vec::new(),
            chief_spec: ModelSpec::parse("claude:fable").unwrap(),
            worker_specs: Vec::new(),
            reviewer_spec: None,
            full_access: false,
            sugento_tools_only: false,
            live_session: true,
            next_id: 0,
            last_mail: 0,
            max_running: 5,
            max_fix: 3,
            chief_check_minutes: crate::heartbeat::default_chief_minutes(),
            report_minutes: crate::digest::DEFAULT_REPORT_MINUTES,
            lead_check_minutes: crate::heartbeat::default_lead_minutes(),
            quiet_minutes: crate::resume::default_quiet_minutes(),
            columns,
            bad_column_sets: 0,
            profile: Profile::Auto,
            last_column_id: 0,
            user_order: false,
            suggested: Vec::new(),
            column_time: Default::default(),
            mode: Mode::default(),
            queue: Vec::new(),
            talk_in_general: Some(BTreeSet::new()),
            open_threads: BTreeSet::new(),
            decisions: Vec::new(),
            decided: 0,
            goal: String::new(),
            brief_edits: 0,
        }
    }

    #[test]
    fn a_broken_column_setup_is_repaired() {
        let mut columns = default_columns();
        columns.remove(4);
        columns.push(columns[0].clone());
        for column in &mut columns {
            column.shown = false;
        }
        columns[1].name = "QA".to_owned();
        let mut project = project(columns);
        project.ensure_columns();
        assert_eq!(project.columns.len(), 5);
        assert!(project.columns.iter().any(|column| column.shown));
        assert_eq!(project.column_title(Kind::InReview), "QA");
        assert_eq!(project.column_title(Kind::Shipped), "Shipped");
        let mut ids: Vec<u64> = project.columns.iter().map(|c| c.id).collect();
        ids.sort();
        assert_eq!(ids, [1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_kind_finds_its_first_column() {
        let mut columns = default_columns();
        columns.push(BoardColumn {
            id: 6,
            name: "Testing".to_owned(),
            ..columns[0].clone()
        });
        let mut project = project(columns);
        project.ensure_columns();
        // Two columns of one kind are both kept.
        assert_eq!(project.columns.len(), 6);
        assert_eq!(project.column_of(Kind::Working).map(|c| c.id), Some(1));
        assert_eq!(project.column_of(Kind::Ready).map(|c| c.id), Some(4));
    }

    #[test]
    fn a_card_never_falls_into_a_hidden_column() {
        let mut columns = default_columns();
        columns.push(BoardColumn {
            id: 6,
            name: "Testing".to_owned(),
            ..columns[0].clone()
        });
        columns[0].shown = false;
        let mut project = project(columns);
        let mut card = crate::demo::state().projects[0].cards[0].clone();
        card.kind = Kind::Working;
        card.marks = Default::default();
        (card.closed, card.merged) = (false, false);
        card.merged_at = 0;
        assert_eq!(project.column_for(&card).map(|c| c.id), Some(6));
        // With every column of the kind hidden, the card still shows.
        project.columns[5].shown = false;
        project.cards = vec![card];
        let at = project.column_for(&project.cards[0]).unwrap();
        assert!(project.shows(at));
    }

    #[test]
    fn a_project_without_columns_stays_empty() {
        let mut project = project(Vec::new());
        project.ensure_columns();
        project.refresh_cards();
        assert!(project.columns.is_empty());
        assert!(project.column_of(Kind::Working).is_none());
        assert_eq!(project.column_title(Kind::Working), "Building");
        // Saved empty, it does not turn into the four old columns on load.
        let saved = serde_json::to_string(&project).unwrap();
        let loaded: Project = serde_json::from_str(&saved).unwrap();
        assert!(loaded.columns.is_empty());
    }
}

#[cfg(test)]
mod effort_tests {
    use super::*;

    #[test]
    fn data_saved_before_the_reviewer_setting_still_loads_as_automatic() {
        let state: State = serde_json::from_str(include_str!("testdata/state-0.10.13.json"))
            .expect("old data loads");
        let project = &state.projects[0];
        assert!(project.reviewer_spec.is_none());
        // An unset reviewer is the old behaviour: the cheapest other model.
        let author = project.worker_specs[0].clone();
        assert_eq!(
            crate::review::reviewer_model(project, &author),
            crate::review::pick(&project.worker_specs, &author)
        );
    }

    #[test]
    fn data_saved_before_effort_still_loads() {
        let state: State = serde_json::from_str(include_str!("testdata/state-0.10.13.json"))
            .expect("old data loads");
        let project = &state.projects[0];
        assert_eq!(project.chief_spec.label(), "claude:opus");
        assert_eq!(project.chief_spec.effort, "");
        assert!(project.agents.iter().all(|a| a.spec.effort.is_empty()));
        // An unset effort is not written, so the data reads as before.
        let saved = serde_json::to_string(&project.chief_spec).unwrap();
        assert!(!saved.contains("effort"), "{saved}");
    }

    #[test]
    fn effort_is_part_of_the_written_name() {
        let spec = ModelSpec::parse("claude:sonnet@high").unwrap();
        assert_eq!(
            (spec.model.as_str(), spec.effort.as_str()),
            ("sonnet", "high")
        );
        assert_eq!(spec.label(), "claude:sonnet@high");
        assert_eq!(ModelSpec::parse("codex@low").unwrap().label(), "codex@low");
        // Anything else after `@` belongs to the model's name.
        assert_eq!(ModelSpec::parse("gemini:pro@001").unwrap().model, "pro@001");
    }

    #[test]
    fn a_click_adds_drops_or_changes_a_worker_model() {
        let mut picked = vec!["claude:sonnet".to_owned()];
        toggle_model(&mut picked, "codex".to_owned());
        toggle_model(&mut picked, "claude:sonnet@high".to_owned());
        assert_eq!(picked, ["claude:sonnet@high", "codex"]);
        toggle_model(&mut picked, "claude:sonnet@high".to_owned());
        assert_eq!(picked, ["codex"]);
    }
}

#[cfg(test)]
mod typed_model_tests {
    use super::*;

    #[test]
    fn codex_worker_specs_keep_the_model_and_effort() {
        for (raw, model) in [
            ("codex@medium", ""),
            ("codex:gpt-6.3-astra@medium", "gpt-6.3-astra"),
        ] {
            let spec = ModelSpec::parse(raw).unwrap();
            assert_eq!(spec.provider, Provider::Codex);
            assert_eq!(spec.model, model);
            assert_eq!(spec.effort, "medium");
            assert_eq!(spec.label(), raw);
            let saved = serde_json::to_string(&spec).unwrap();
            assert_eq!(serde_json::from_str::<ModelSpec>(&saved).unwrap(), spec);
        }
    }

    /// Models that could only be typed (the boxes are gone) still load.
    #[test]
    fn a_typed_model_survives_saving_and_loading() {
        let old = r#"[{"provider":"Codex","model":"gpt-5"},{"provider":"Claude","model":"claude-opus-4-1"}]"#;
        let specs: Vec<ModelSpec> = serde_json::from_str(old).unwrap();
        let labels: Vec<String> = specs.iter().map(ModelSpec::label).collect();
        assert_eq!(labels, ["codex:gpt-5", "claude:claude-opus-4-1"]);
        assert_eq!(ModelSpec::parse(&labels[0]), Some(specs[0].clone()));
    }
}

/// A message the user holds back while the agent is busy; it shows as a card.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Held {
    pub id: u64,
    pub text: String,
    /// The chat thread it was typed in.
    #[serde(default)]
    pub thread: Thread,
    /// The images attached to it, saved as files. Old files have none.
    #[serde(default)]
    pub images: Vec<PathBuf>,
    /// A plain message that waits for the end of the running turn (live
    /// sessions): it goes out then, whatever happened to the turn, unlike a
    /// card the user chose to hold.
    #[serde(default)]
    pub auto: bool,
}

impl Agent {
    /// Holds a message back, with its saved images. Returns its id.
    pub fn hold(&mut self, text: String, thread: Thread, images: Vec<PathBuf>) -> u64 {
        let id = self.held.iter().map(|h| h.id).max().unwrap_or(0) + 1;
        self.held.push(Held {
            id,
            text,
            thread,
            images,
            auto: false,
        });
        id
    }

    /// Queues a plain message for the end of the running turn.
    pub fn queue(&mut self, text: String, thread: Thread) -> u64 {
        let id = self.hold(text, thread, Vec::new());
        if let Some(held) = self.held.last_mut() {
            held.auto = true;
        }
        id
    }

    /// Takes the queued plain messages out, oldest first; held cards stay.
    pub fn unqueue(&mut self) -> Vec<Held> {
        let (auto, kept) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|held| held.auto);
        self.held = kept;
        auto
    }

    /// Takes one held message out, if it is still there.
    pub fn unhold(&mut self, id: u64) -> Option<Held> {
        let at = self.held.iter().position(|h| h.id == id)?;
        Some(self.held.remove(at))
    }

    /// Takes all held messages out, oldest first.
    pub fn unhold_all(&mut self) -> Vec<Held> {
        std::mem::take(&mut self.held)
    }
}

#[cfg(test)]
mod live_default_tests {
    use super::*;

    fn load(extra: &str) -> Project {
        let mut state: serde_json::Value =
            serde_json::from_str(include_str!("testdata/state-0.10.13.json")).unwrap();
        let project = &mut state["projects"][0];
        project.as_object_mut().unwrap().remove("live_session");
        if !extra.is_empty() {
            project["live_session"] = serde_json::from_str(extra).unwrap();
        }
        serde_json::from_value::<State>(state)
            .unwrap()
            .projects
            .remove(0)
    }

    #[test]
    fn live_sessions_are_on_for_old_data_and_fresh_projects_and_off_stays_off() {
        assert!(load("").live_session, "an old file without the field");
        assert!(load("true").live_session);
        assert!(!load("false").live_session, "set off by hand stays off");
        assert!(
            super::lane_tests::project(Vec::new()).live_session,
            "a fresh project"
        );
    }
}
