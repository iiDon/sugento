//! Sugento's own MCP server: agents call tools on it during a turn
//! (#124, #126, #127). Off unless the app is started with `SUGENTO_MCP=1`.
//!
//! A tool call becomes the same `Action` as in the `sugento` block and is
//! carried out the same way. When a turn's tools are connected, `tell` and
//! `done` in its block are not carried out, so nothing happens twice.
//!
//! It listens on a loopback port and speaks the "streamable HTTP" form of
//! MCP with plain JSON replies. Each turn gets its own token, written into a
//! config file only its owner can read; the token is never in the command
//! line, the environment, the saved state or the log. Who is calling comes
//! from the token alone. Every call is checked again by the app when it is
//! carried out, so a call that waits while the user presses Stop is refused.
//!
//! Which turn a call belongs to (#350, #363). A turn on the usual runner
//! (Claude Code with `--mcp-config`, Codex with its `-p` profile) gets a token
//! of its own, revoked when the turn ends; a turn that falls back from a live
//! process gets a new one too. So a late call of such a turn carries its own
//! token and is refused with a plain answer however late it connects, even
//! after a flood. A live process (Claude Code's open session, `codex
//! app-server`) is given its server once, when it starts, and neither CLI can
//! take a new header per turn: its one token is bound to each turn in turn.
//! There a call is tied to its turn by when its connection was taken in,
//! marked in the door's queue at every change. The gap left: a connect of an
//! interrupted turn that never got into the queue (the kernel refused it) and
//! is retried by the client after the next turn was bound counts as that
//! turn's. The next turn is bound only after the interrupted one has ended
//! (`Live::settled`), which makes that need a flood and a client that keeps
//! retrying a call it was told to drop.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use iced::Task;
use iced::futures::channel::{mpsc, oneshot};
use iced::futures::{SinkExt, Stream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::actions::Action;
use crate::model::{AgentId, Project, Role};
use crate::roles::{self, Caller, Verb};

pub mod outside;
pub(crate) mod private;
pub mod project;

/// The name the server has in the tools' config; tools show as `mcp__sugento__*`.
pub const NAME: &str = "sugento";

const PROTOCOL: &str = "2025-06-18";
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 256 * 1024;
const MAX_LOG: u64 = 1024 * 1024;
const READ_LIMIT: Duration = Duration::from_secs(10);
/// A busy app gives an error the agent can retry, not a hang.
const ANSWER_LIMIT: Duration = Duration::from_secs(30);

/// A token. Never shown when printed for debugging.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Secret(String);

impl Secret {
    fn random() -> io::Result<Self> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        Ok(Self(bytes.iter().map(|b| format!("{b:02x}")).collect()))
    }

    /// The text with the token hidden.
    pub fn hide(&self, text: &str) -> String {
        text.replace(&self.0, "***")
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// What the tool needs to reach the server for one turn.
#[derive(Clone, Debug)]
pub struct Attach {
    /// The config file that names the server and holds the token.
    pub config: PathBuf,
    /// The filtered copy of the repo's servers, loaded before ours.
    pub project: Option<PathBuf>,
    pub token: Secret,
}

impl Attach {
    /// Sugento's server of a Codex pass, as `codex app-server` takes it: one
    /// key of the chat's `config`, sent on standard input (`-p` is refused
    /// there). The address is read from the pass's own profile file, so it is
    /// the same server and token; the token is in no argument or variable.
    pub fn codex_server(&self) -> Option<(String, Value)> {
        let text = std::fs::read_to_string(&self.config).ok()?;
        let url = text
            .lines()
            .find_map(|line| line.strip_prefix("url = \"")?.strip_suffix('"'))?;
        let server = json!({
            "url": url,
            "http_headers": {"Authorization": format!("Bearer {}", self.token.0)},
            "default_tools_approval_mode": "approve",
        });
        Some((format!("mcp_servers.{NAME}"), server))
    }
}

/// The turn number of a token that is bound to no turn (between the turns of
/// a live session). Real turns count from 1.
pub const IDLE: u64 = 0;

/// Whose token it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owner {
    /// The project's place in the list; it cannot change while a turn runs.
    pub project: usize,
    pub agent: AgentId,
    /// The number of the turn.
    pub turn: u64,
}

/// Counts every bind, unbind and new token. A token remembers the count of its
/// last change; a connection remembers the count when it was accepted. A call
/// on a connection accepted before the token's last change is from an earlier
/// turn, however late the server read it (#350).
static EPOCH: AtomicU64 = AtomicU64::new(0);

fn tick() -> u64 {
    EPOCH.fetch_add(1, Ordering::SeqCst) + 1
}

/// The longest `bind` (or any change of a token) spends marking the queue of
/// the door. A full backlog may refuse the mark; it is tried again until then.
const DRAIN_LIMIT: Duration = Duration::from_millis(250);

/// Marks, in the queue of waiting connections, the point where a token
/// changed (the count it changed to). The accept thread takes the connections
/// in the order they arrived, so every connection taken in before a mark was
/// waiting when the token changed, and is of the earlier turn (#350, #363).
/// Set once the server runs.
type Drain = Arc<Mutex<Option<Arc<dyn Fn(u64) + Send + Sync>>>>;

/// The marks that were sent and are not yet taken in, by the address of the
/// connection that makes the mark; and how many connections were taken in.
#[derive(Default)]
struct Marks {
    pending: Mutex<HashMap<std::net::SocketAddr, (u64, std::net::TcpStream)>>,
    accepted: AtomicU64,
    /// The latest change whose mark went into the queue.
    marked: AtomicU64,
    /// The server stopped: a mark still owed is given up.
    stopped: std::sync::atomic::AtomicBool,
}

/// Writes a mark into the queue of the door at `address`, trying again until
/// `limit`. Returns whether the mark went into the queue.
fn write_mark(marks: &Marks, address: std::net::SocketAddr, count: u64, limit: Duration) -> bool {
    let until = std::time::Instant::now() + limit;
    loop {
        let mut pending = marks.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if let Ok(client) =
            std::net::TcpStream::connect_timeout(&address, Duration::from_millis(50))
        {
            if let Ok(local) = client.local_addr() {
                pending.insert(local, (count, client));
                marks.marked.fetch_max(count, Ordering::SeqCst);
            }
            return true;
        }
        drop(pending);
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A mark the full door refused, written once there is room. Until then the
/// accept thread stamps what it takes in with the count before the change, so
/// a late call of the earlier turn is refused, never carried out; a call of
/// the new turn that comes in a flood is refused too, with a plain answer it
/// can try again (#363). Ends early once a later change was marked: that mark
/// stands for this one too.
fn mark_later(marks: &Marks, address: std::net::SocketAddr, count: u64) {
    while !marks.stopped.load(Ordering::SeqCst) && marks.marked.load(Ordering::SeqCst) < count {
        if write_mark(marks, address, count, DRAIN_LIMIT) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Counts a change of a token and marks it at the door. Called with the lock
/// of the tokens held, so the marks come in the order of the counts.
fn changed(drain: &Drain) -> u64 {
    let count = tick();
    let mark = drain.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some(mark) = mark {
        mark(count);
    }
    count
}

/// A live token: whose it is, the role it had when the turn started, whether
/// the tool has asked for our tools with it, and the count of its last change.
type Tokens = Arc<Mutex<HashMap<Secret, (Owner, Role, bool, u64)>>>;

/// The fingerprints of the latest revoked tokens, so a late call with one is
/// told plainly that its turn is over (#363). Only a fingerprint is kept.
type Retired = Arc<Mutex<VecDeque<[u8; 32]>>>;

/// How many revoked tokens are remembered.
const RETIRED: usize = 1024;

fn fingerprint(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// The answer to a call that came too late for its turn.
const OVER: &str = "This turn is over, so nothing was done.";

fn lock(tokens: &Tokens) -> MutexGuard<'_, HashMap<Secret, (Owner, Role, bool, u64)>> {
    tokens.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The right to call, for one turn. Dropping it revokes the token and
/// deletes its file.
pub struct Pass {
    attach: Attach,
    tokens: Tokens,
    drain: Drain,
    retired: Retired,
}

impl Pass {
    pub fn attach(&self) -> Attach {
        self.attach.clone()
    }

    pub fn listed(&self) -> bool {
        lock(&self.tokens)
            .get(&self.attach.token)
            .is_some_and(|(_, _, listed, _)| *listed)
    }

    /// Makes the token work for this turn of a live session, and nothing
    /// else: the entry of the token now names this owner and role. Called
    /// under the session's lock, before the message is written.
    pub fn bind(&self, owner: Owner, role: Role) {
        let mut tokens = lock(&self.tokens);
        let count = changed(&self.drain);
        // A live client can list once while opening the chat, before the
        // first bind, and use that same list for every turn.
        let listed = tokens
            .get(&self.attach.token)
            .is_some_and(|(_, previous, listed, _)| *listed && previous == &role);
        tokens.insert(self.attach.token.clone(), (owner, role, listed, count));
    }

    /// The turn is over: a tool call with the token is refused until the next
    /// `bind`, but the server still answers `initialize`, `ping` and
    /// `tools/list`, so the tool's own reconnect or a late request does not
    /// leave it without tools. The file stays; the token is the process's.
    pub fn unbind(&self) {
        let mut tokens = lock(&self.tokens);
        if let Some((owner, _, _, count)) = tokens.get_mut(&self.attach.token) {
            owner.turn = IDLE;
            *count = changed(&self.drain);
        }
    }

    /// Adds the repo's servers to this turn.
    pub fn add_project(&mut self, config: &str) -> io::Result<()> {
        let path = self.attach.config.with_extension("project.json");
        let mut file = private::create(&path)?;
        self.attach.project = Some(path);
        file.write_all(config.as_bytes())
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        // Revoked first: the file is of no use from here on.
        let mut tokens = lock(&self.tokens);
        if tokens.remove(&self.attach.token).is_some() {
            let mut retired = self.retired.lock().unwrap_or_else(PoisonError::into_inner);
            if retired.len() >= RETIRED {
                retired.pop_front();
            }
            retired.push_back(fingerprint(&self.attach.token.0));
        }
        drop(tokens);
        let _ = std::fs::remove_file(&self.attach.config);
        if let Some(project) = &self.attach.project {
            let _ = std::fs::remove_file(project);
        }
    }
}

/// The app's side of the server.
#[derive(Clone)]
pub struct Server {
    port: u16,
    folder: PathBuf,
    tokens: Tokens,
    drain: Drain,
    marks: Arc<Marks>,
    retired: Retired,
    /// Where Codex keeps its config; see `use_codex_home`.
    codex_home: Option<PathBuf>,
}

/// How a Codex profile of ours ends.
pub const PROFILE: &str = ".config.toml";

impl Server {
    /// Opens the port and clears the config files a crash left behind. Serve
    /// the listener with `serve`.
    pub fn bind(folder: PathBuf) -> io::Result<(Server, TcpListener)> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&folder)?;
        for entry in std::fs::read_dir(&folder)?.flatten() {
            if entry.path().extension().is_some_and(|e| e == "json") {
                std::fs::remove_file(entry.path())?;
            }
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let server = Server {
            port: listener.local_addr()?.port(),
            folder,
            tokens: Tokens::default(),
            drain: Drain::default(),
            marks: Arc::default(),
            retired: Retired::default(),
            codex_home: None,
        };
        Ok((server, listener))
    }

    /// Answers requests for as long as the stream is polled. Each tool call
    /// comes out as a `Call`, for the app to answer.
    pub fn serve(&self, listener: TcpListener) -> impl Stream<Item = Call> + Send + 'static {
        let door = Door {
            port: self.port,
            folder: self.folder.clone(),
            tokens: self.tokens.clone(),
            drain: self.drain.clone(),
            marks: self.marks.clone(),
            retired: self.retired.clone(),
        };
        iced::stream::channel(32, async move |calls| accept(listener, door, calls).await)
    }

    /// Codex reads a named profile from its home folder only, so that is
    /// where a turn's file goes. In that folder Sugento creates and deletes
    /// its own profiles and touches nothing else.
    ///
    /// Profiles a crash left are removed here. The name keeps apart other
    /// data folders, and the process id in it a second copy of the app on
    /// the same one: its profiles stay while it runs. This process has none
    /// yet, so one with its id is from an earlier process.
    pub fn use_codex_home(&mut self, home: PathBuf) {
        let ours = self.profiles();
        for entry in std::fs::read_dir(&home).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let owner = profile_owner(&name.to_string_lossy(), &ours);
            if owner.is_some_and(|pid| pid == std::process::id() || !private::running(pid)) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        self.codex_home = Some(home);
    }

    /// How the names of this app's profiles start.
    fn profiles(&self) -> String {
        let hash = Sha256::digest(self.folder.as_os_str().as_encoded_bytes());
        let tag: String = hash[..4].iter().map(|b| format!("{b:02x}")).collect();
        format!("sugento-{tag}-")
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }

    /// A new token for one turn of Claude Code, and its config file.
    pub fn pass(&self, owner: Owner, role: Role) -> io::Result<Pass> {
        let token = Secret::random()?;
        let config = self
            .folder
            .join(format!("{}-{}.json", std::process::id(), owner.turn));
        let text = json!({"mcpServers": {NAME: {
            "type": "http",
            "url": self.url(),
            "headers": {"Authorization": format!("Bearer {}", token.0)},
        }}})
        .to_string();
        self.issue(owner, role, token, config, &text)
    }

    /// The same for Codex: a profile that holds the header, so the token is
    /// in no environment and on no command line.
    pub fn pass_codex(&self, owner: Owner, role: Role) -> io::Result<Pass> {
        let token = Secret::random()?;
        let home = self
            .codex_home
            .as_ref()
            .ok_or_else(|| io::Error::other("Codex's folder is not known"))?;
        // A folder that is not there is not made: only our own file is.
        let (ours, pid) = (self.profiles(), std::process::id());
        let config = home.join(format!("{ours}{pid}-{}{PROFILE}", owner.turn));
        // The values are a local address and hex digits: nothing to escape.
        let text = format!(
            "[mcp_servers.{NAME}]\nurl = \"{}\"\n\
             http_headers = {{ \"Authorization\" = \"Bearer {}\" }}\n\
             default_tools_approval_mode = \"approve\"\n",
            self.url(),
            token.0
        );
        self.issue(owner, role, token, config, &text)
    }

    fn issue(
        &self,
        owner: Owner,
        role: Role,
        token: Secret,
        config: PathBuf,
        text: &str,
    ) -> io::Result<Pass> {
        let mut file = private::create(&config)?;
        // Held from here on, so a failed write leaves no file behind.
        let pass = Pass {
            attach: Attach {
                config,
                project: None,
                token: token.clone(),
            },
            tokens: self.tokens.clone(),
            drain: self.drain.clone(),
            retired: self.retired.clone(),
        };
        file.write_all(text.as_bytes())?;
        let mut tokens = lock(&self.tokens);
        let count = changed(&self.drain);
        tokens.insert(token, (owner, role, false, count));
        Ok(pass)
    }

    /// Whose token this is now; `None` once it was revoked.
    pub fn owner(&self, token: &Secret) -> Option<Owner> {
        lock(&self.tokens).get(token).map(|(owner, ..)| *owner)
    }

    /// Was the token changed (bound, unbound) after `accepted`, the count at
    /// which a call's connection was accepted? A revoked token counts as
    /// changed.
    fn changed_since(&self, token: &Secret, accepted: u64) -> bool {
        lock(&self.tokens)
            .get(token)
            .is_none_or(|(.., changed)| *changed > accepted)
    }

    /// The pass may belong to the turn, the live process, or the fallback
    /// stream. The owner identifies it in all three cases.
    pub fn listed(&self, owner: Owner) -> bool {
        lock(&self.tokens)
            .values()
            .any(|(bound, _, listed, _)| *listed && *bound == owner)
    }

    pub(crate) fn log(&self, line: &str) {
        log(&self.folder, line);
    }
}

/// The process that made a profile with this name; `None` for any other file,
/// also one of the user's that merely starts like ours.
fn profile_owner(name: &str, ours: &str) -> Option<u32> {
    let rest = name.strip_prefix(ours)?.strip_suffix(PROFILE)?;
    let (pid, turn) = rest.split_once('-')?;
    turn.parse::<u64>().ok()?;
    pid.parse().ok()
}

/// The tools of the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// Says who the caller is.
    Whoami,
    /// `tell`, during the turn.
    Send,
    /// `done` (or a `report` that the task failed), during the turn.
    ReportDone,
    /// The messages waiting for the caller, without ending its turn.
    CheckMail,
    /// `ask_user`, during the turn.
    Ask,
    /// The card tools: the block's actions of the same names.
    MoveCard,
    FinishCard,
    ReopenCard,
    /// Orchestrator only: the user's latest message is about a card.
    MoveToThread,
    /// Orchestrator only: the decisions list and the project goal.
    NoteDecision,
    SetGoal,
    /// Team lead only: start or plan a worker, and ask for a review.
    Spawn,
    Queue,
    RequestReview,
    /// Team lead only: GitHub sub-issues and labels.
    SubIssue,
    SetLabels,
    /// The column tools.
    SetColumns,
    AddColumn,
    RenameColumn,
    MoveColumn,
    RemoveColumn,
    SuggestColumn,
    /// The steps on a task card.
    SetSteps,
    UpdateStep,
    SetBadges,
    SetFields,
    SetLinks,
    SetStatusLine,
    SetProgress,
    SetNote,
    SetEmoji,
    SetAccent,
    /// Orchestrator only: the status report card for the user.
    SetStatus,
    /// Orchestrator only: make a new repo.
    AddRepo,
}

impl Tool {
    pub const ALL: [Tool; 34] = [
        Tool::Whoami,
        Tool::Send,
        Tool::ReportDone,
        Tool::CheckMail,
        Tool::Ask,
        Tool::MoveCard,
        Tool::FinishCard,
        Tool::ReopenCard,
        Tool::MoveToThread,
        Tool::NoteDecision,
        Tool::SetGoal,
        Tool::Spawn,
        Tool::Queue,
        Tool::RequestReview,
        Tool::SubIssue,
        Tool::SetLabels,
        Tool::SetColumns,
        Tool::AddColumn,
        Tool::RenameColumn,
        Tool::MoveColumn,
        Tool::RemoveColumn,
        Tool::SuggestColumn,
        Tool::SetSteps,
        Tool::UpdateStep,
        Tool::SetBadges,
        Tool::SetFields,
        Tool::SetLinks,
        Tool::SetStatusLine,
        Tool::SetProgress,
        Tool::SetNote,
        Tool::SetEmoji,
        Tool::SetAccent,
        Tool::SetStatus,
        Tool::AddRepo,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Tool::Whoami => "whoami",
            Tool::Send => "send",
            Tool::ReportDone => "report_done",
            Tool::CheckMail => "check_mail",
            Tool::Ask => "ask",
            Tool::MoveCard => "move_card",
            Tool::FinishCard => "finish_card",
            Tool::ReopenCard => "reopen_card",
            Tool::MoveToThread => "move_to_thread",
            Tool::NoteDecision => "note_decision",
            Tool::SetGoal => "set_goal",
            Tool::Spawn => "spawn",
            Tool::Queue => "queue",
            Tool::RequestReview => "request_review",
            Tool::SubIssue => "sub_issue",
            Tool::SetLabels => "set_labels",
            Tool::SetColumns => "set_columns",
            Tool::AddColumn => "add_column",
            Tool::RenameColumn => "rename_column",
            Tool::MoveColumn => "move_column",
            Tool::RemoveColumn => "remove_column",
            Tool::SuggestColumn => "suggest_column",
            Tool::SetSteps => "set_steps",
            Tool::UpdateStep => "update_step",
            Tool::SetBadges => "set_badges",
            Tool::SetFields => "set_fields",
            Tool::SetLinks => "set_links",
            Tool::SetStatusLine => "set_status_line",
            Tool::SetProgress => "set_progress",
            Tool::SetNote => "set_note",
            Tool::SetEmoji => "set_emoji",
            Tool::SetAccent => "set_accent",
            Tool::SetStatus => "set_status",
            Tool::AddRepo => "add_repo",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    /// The action of the block this tool does.
    pub fn replaces(self) -> Option<Verb> {
        match self {
            Tool::Whoami | Tool::CheckMail => None,
            Tool::Send => Some(Verb::Tell),
            Tool::ReportDone => Some(Verb::Done),
            Tool::Ask => Some(Verb::AskUser),
            Tool::MoveCard => Some(Verb::MoveCard),
            Tool::FinishCard => Some(Verb::FinishCard),
            Tool::ReopenCard => Some(Verb::ReopenCard),
            Tool::MoveToThread => Some(Verb::MoveToThread),
            Tool::NoteDecision | Tool::SetGoal => Some(Verb::Brief),
            Tool::Spawn => Some(Verb::Spawn),
            Tool::Queue => Some(Verb::Queue),
            Tool::RequestReview => Some(Verb::RequestReview),
            Tool::SubIssue | Tool::SetLabels => Some(Verb::Issues),
            Tool::SetColumns
            | Tool::AddColumn
            | Tool::RenameColumn
            | Tool::MoveColumn
            | Tool::RemoveColumn => Some(Verb::Columns),
            Tool::SuggestColumn => Some(Verb::SuggestColumn),
            Tool::SetSteps => Some(Verb::SetSteps),
            Tool::UpdateStep => Some(Verb::UpdateStep),
            Tool::SetBadges => Some(Verb::SetBadges),
            Tool::SetFields => Some(Verb::SetFields),
            Tool::SetLinks => Some(Verb::SetLinks),
            Tool::SetStatusLine => Some(Verb::SetStatusLine),
            Tool::SetProgress => Some(Verb::SetProgress),
            Tool::SetNote => Some(Verb::SetNote),
            Tool::SetEmoji => Some(Verb::SetEmoji),
            Tool::SetAccent => Some(Verb::SetAccent),
            Tool::SetStatus => Some(Verb::StatusReport),
            Tool::AddRepo => Some(Verb::AddRepo),
        }
    }

    /// Why this role may not call the tool: the table of `roles`.
    pub fn may(self, role: &Role) -> Result<(), &'static str> {
        self.replaces()
            .map_or(Ok(()), |verb| roles::may(role, verb))
    }

    fn listing(self) -> Value {
        let (description, properties, required) = match self {
            Tool::Whoami => (
                "Your address, role, project, repo and card.",
                json!({}),
                json!([]),
            ),
            Tool::Send => (
                "Message any other agent by address, or `user`. A busy agent reads it when its current step ends.",
                json!({"to": {"type": "string"}, "text": {"type": "string"}, "now": {"type": "boolean", "description": "Only if it cannot wait: cuts the agent's current step. Works from the orchestrator, and from a lead to its own workers."}}),
                json!(["to", "text"]),
            ),
            Tool::ReportDone => (
                "Say your task is finished, or that you could not finish it. Call it once.",
                json!({
                    "outcome": {"type": "string", "enum": ["success", "failed"]},
                    "did": {"type": "string", "description": "What you did."},
                    "found": {"type": "string", "description": "What you found."},
                    "left": {"type": "string", "description": "What is left."},
                }),
                json!(["outcome", "did"]),
            ),
            Tool::CheckMail => (
                "Messages that arrived since your turn began. Each is shown once.",
                json!({}),
                json!([]),
            ),
            Tool::Ask => (
                "Ask the user for a decision only a human can make. The answer comes later as a message.",
                json!({
                    "question": {"type": "string"},
                    "options": {"type": "array", "items": {"type": "string"}, "description": "Fixed answers to offer."},
                }),
                json!(["question"]),
            ),
            Tool::MoveCard => (
                "Put an open card in another column. The app still moves it when its state really changes.",
                json!({
                    "card": {"type": "integer"},
                    "column": {"type": "string", "description": "The column's name."},
                    "reason": {"type": "string", "description": "One line."},
                }),
                json!(["card", "column"]),
            ),
            Tool::MoveToThread => (
                "Move the user's latest General message, and your answer, to this card's thread.",
                json!({"card": {"type": "integer"}}),
                json!(["card"]),
            ),
            Tool::NoteDecision => (
                "Record a decision in one line; every thread is told it once. `card`: by default this thread's.",
                json!({"text": {"type": "string"}, "card": {"type": "integer"}}),
                json!(["text"]),
            ),
            Tool::SetGoal => (
                "Set the project goal in one or two lines; every thread is told it. Empty clears it.",
                json!({"text": {"type": "string"}}),
                json!(["text"]),
            ),
            Tool::FinishCard => (
                "End a card's task. Its worker is stopped and the card rests in a done column.",
                json!({
                    "card": {"type": "integer"},
                    "outcome": {"type": "string", "enum": ["success", "cancelled", "failed"]},
                    "summary": {"type": "string", "description": "One line on what came of it."},
                    "column": {"type": "string", "description": "A done column; the first one when left out."},
                }),
                json!(["card", "outcome", "summary"]),
            ),
            Tool::ReopenCard => (
                "Take an ended card's task up again and tell its worker why.",
                json!({
                    "card": {"type": "integer"},
                    "reason": {"type": "string", "description": "One line."},
                    "column": {"type": "string", "description": "Where to put it."},
                }),
                json!(["card", "reason"]),
            ),
            Tool::Spawn => (
                "Start a worker on one task now. Refused when the issue already has a worker or a queued task.",
                json!({
                    "title": {"type": "string"},
                    "task": {"type": "string", "description": "Self-contained instructions."},
                    "issue": {"type": "integer", "description": "Its GitHub issue."},
                    "branch": {"type": "string"},
                    "model": {"type": "string"},
                }),
                json!(["title", "task"]),
            ),
            Tool::Queue => (
                "Queue a task or replace a waiting one. Refused if the issue already has a worker.",
                json!({
                    "title": {"type": "string"},
                    "task": {"type": "string", "description": "Self-contained instructions."},
                    "issue": {"type": "integer", "description": "Its GitHub issue."},
                    "branch": {"type": "string"},
                    "model": {"type": "string"},
                    "files": {"type": "array", "items": {"type": "string"}, "description": "Files it will touch."},
                    "after": {"type": "array", "items": {"type": "integer"}, "description": "Issues that must be merged first."},
                }),
                json!(["title", "task", "issue"]),
            ),
            Tool::RequestReview => (
                "Have the app look at the card's pull request now; its own rules then decide, including Autopilot merge. At most once per 30 seconds per card.",
                json!({"card": {"type": "integer"}}),
                json!(["card"]),
            ),
            Tool::SubIssue => (
                "Put an issue under a parent issue as a GitHub sub-issue: an existing one (`issue`) or a new one made from `title` and `body`. `labels` go on it too; a missing label is made first. The result comes as a message when a new issue was made or it failed.",
                json!({
                    "parent": {"type": "integer", "description": "The parent issue's number."},
                    "issue": {"type": "integer", "description": "An existing issue to put under it."},
                    "title": {"type": "string", "description": "For a new issue."},
                    "body": {"type": "string", "description": "For a new issue: what done looks like."},
                    "labels": {"type": "array", "maxItems": 10, "items": {"type": "string"}, "description": "For example bug, P2 next, area:web."},
                }),
                json!(["parent"]),
            ),
            Tool::SetLabels => (
                "Add labels to an issue and take others off; its other labels stay. A missing label is made first. A failure comes as a message.",
                json!({
                    "issue": {"type": "integer"},
                    "labels": {"type": "array", "maxItems": 10, "items": {"type": "string"}, "description": "Labels to add."},
                    "remove": {"type": "array", "maxItems": 10, "items": {"type": "string"}, "description": "Labels to take off."},
                }),
                json!(["issue"]),
            ),
            Tool::SetColumns => (
                "Set all the board's columns at once, in order.",
                json!({"columns": {"type": "array", "items": {
                    "type": "object",
                    "properties": column_properties(),
                    "required": ["name", "kind"],
                }}}),
                json!(["columns"]),
            ),
            Tool::AddColumn => {
                let mut properties = column_properties();
                properties["after"] = json!({"type": "string", "description": "The column before it; at the end when left out."});
                (
                    "Add one column to the board.",
                    properties,
                    json!(["name", "kind"]),
                )
            }
            Tool::RenameColumn => (
                "Rename a column, or change what it means.",
                json!({
                    "column": {"type": "string", "description": "The name it has now."},
                    "name": {"type": "string", "description": "The new name."},
                    "meaning": {"type": "string"},
                }),
                json!(["column", "name"]),
            ),
            Tool::MoveColumn => (
                "Move a column after another one, or to the front.",
                json!({"column": {"type": "string"}, "after": {"type": "string"}}),
                json!(["column"]),
            ),
            Tool::RemoveColumn => (
                "Remove a column. Its cards move to a column of the same kind.",
                json!({"column": {"type": "string"}}),
                json!(["column"]),
            ),
            Tool::SuggestColumn => {
                let mut properties = column_properties();
                properties["why"] = json!({"type": "string"});
                (
                    "Ask the orchestrator for a new column.",
                    properties,
                    json!(["name", "kind"]),
                )
            }
            Tool::SetSteps => (
                "Set the steps on a task card: at most 12, of 6 words each.",
                json!({
                    "card": {"type": "integer"},
                    "steps": {"type": "array", "items": {
                        "type": "object",
                        "properties": {"title": {"type": "string"}, "state": step_state()},
                        "required": ["title"],
                    }},
                }),
                json!(["steps"]),
            ),
            Tool::UpdateStep => (
                "Set one step's state; `index` counts from 1.",
                json!({
                    "card": {"type": "integer"},
                    "index": {"type": "integer"},
                    "state": step_state(),
                }),
                json!(["index", "state"]),
            ),
            Tool::SetBadges => (
                "Set up to 4 badges (16 characters each) on a task card.",
                json!({
                    "card": {"type": "integer"},
                    "badges": {"type": "array", "maxItems": 4, "items": {
                        "type": "object",
                        "properties": {"text": {"type": "string"}, "tone": {"type": "string", "enum": ["info", "good", "warn", "bad"]}},
                        "required": ["text"],
                    }},
                }),
                json!(["badges"]),
            ),
            Tool::SetFields => (
                "Set up to 6 rows on a task card (label 20, value 60 characters).",
                json!({
                    "card": {"type": "integer"},
                    "fields": {"type": "array", "maxItems": 6, "items": {
                        "type": "object",
                        "properties": {"label": {"type": "string"}, "value": {"type": "string"}},
                        "required": ["label", "value"],
                    }},
                }),
                json!(["fields"]),
            ),
            Tool::SetLinks => (
                "Set up to 4 https links on a task card (label 30 characters).",
                json!({
                    "card": {"type": "integer"},
                    "links": {"type": "array", "maxItems": 4, "items": {
                        "type": "object",
                        "properties": {"label": {"type": "string"}, "url": {"type": "string"}},
                        "required": ["label", "url"],
                    }},
                }),
                json!(["links"]),
            ),
            Tool::SetStatusLine => (
                "Set the line under a task card's title: at most 10 words (80 characters). Empty text clears it.",
                json!({"card": {"type": "integer"}, "text": {"type": "string"}}),
                json!(["text"]),
            ),
            Tool::SetProgress => (
                "Set a task card's progress bar in percent; null clears it.",
                json!({"card": {"type": "integer"}, "percent": {"type": ["integer", "null"], "minimum": 0, "maximum": 100}}),
                json!(["percent"]),
            ),
            Tool::SetNote => (
                "Set the note shown when a task card is opened: one line, at most 40 words (280 characters). Empty text clears it.",
                json!({"card": {"type": "integer"}, "text": {"type": "string"}}),
                json!(["text"]),
            ),
            Tool::SetEmoji => (
                "Set the one emoji before a task card's title. Empty text clears it.",
                json!({"card": {"type": "integer"}, "emoji": {"type": "string"}}),
                json!(["emoji"]),
            ),
            Tool::SetAccent => (
                "Set a task card's accent colour; null clears it.",
                json!({"card": {"type": "integer"}, "accent": {"type": ["string", "null"], "enum": ["blue", "violet", "pink", "teal", "grey", "brown", null]}}),
                json!(["accent"]),
            ),
            Tool::SetStatus => (
                "Show the user how it is going as one status card in your chat: a headline of at most 10 words and a few items.",
                json!({
                    "headline": {"type": "string"},
                    "items": {"type": "array", "items": {
                        "type": "object",
                        "properties": {
                            "state": {"type": "string", "enum": ["done", "started", "blocked", "needs_you", "info"]},
                            "title": {"type": "string", "description": "At most 8 words."},
                            "ref": {"type": "string", "description": "For example #12."},
                        },
                        "required": ["state", "title"],
                    }},
                    "note": {"type": "string", "description": "Optional, at most 30 words."},
                }),
                json!(["headline"]),
            ),
            Tool::AddRepo => (
                "Make a new repo and add it to the project. The user may be asked first.",
                json!({
                    "name": {"type": "string"},
                    "folder": {"type": "string", "description": "One folder name; the app picks where it goes. Default: the name."},
                    "why": {"type": "string"},
                    "github": {"type": "string", "enum": ["none", "private"], "description": "`private` also makes a private GitHub repo; the user is asked first unless Autopilot may."},
                }),
                json!(["name"]),
            ),
        };
        // No `additionalProperties: false` and no empty `required`: every
        // agent pays for them on every turn, and a call with an unknown
        // argument is refused anyway, with the known ones named.
        let mut schema = json!({"type": "object", "properties": properties});
        if required.as_array().is_some_and(|r| !r.is_empty()) {
            schema["required"] = required;
        }
        json!({
            "name": self.name(),
            "description": description,
            "inputSchema": schema,
        })
    }

    /// The action a call asks for; `None` for a call that changes nothing.
    /// The error says what is wrong with the arguments.
    fn action(self, arguments: &Value) -> Result<Option<Action>, String> {
        let given = arguments
            .as_object()
            .ok_or("`arguments` must be an object.")?;
        let known = self.listing()["inputSchema"]["properties"].clone();
        if let Some(extra) = given.keys().find(|key| known.get(key.as_str()).is_none()) {
            let names: Vec<&str> = known
                .as_object()
                .map(|all| all.keys().map(String::as_str).collect())
                .unwrap_or_default();
            return Err(format!(
                "`{}` has no argument `{extra}`. Its arguments: {}.",
                self.name(),
                names.join(", ")
            ));
        }
        // The board and card tools have the block's names and fields.
        if !matches!(
            self,
            Tool::Whoami | Tool::CheckMail | Tool::Ask | Tool::Send | Tool::ReportDone
        ) {
            // Read exactly as in the block, so the two cannot drift apart.
            let mut call = given.clone();
            // Empty text clears the status line. The four look tools also
            // use empty text or null to clear a value.
            let look = matches!(
                self,
                Tool::SetProgress | Tool::SetNote | Tool::SetEmoji | Tool::SetAccent
            );
            if !look {
                call.retain(|_, value| {
                    !value.is_null()
                        && (matches!(self, Tool::SetStatusLine | Tool::SetGoal)
                            || value.as_str() != Some(""))
                });
            }
            // `set_status` is the block's `status_report`.
            let verb = if self == Tool::SetStatus {
                "status_report"
            } else {
                self.name()
            };
            call.insert("do".to_owned(), verb.into());
            return serde_json::from_value(Value::Object(call))
                .map(Some)
                .map_err(|why| format!("`{}`: {why}.", self.name()));
        }
        let optional = |name: &str| match given.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.trim()).filter(|t| !t.is_empty())),
            Some(_) => Err(format!("`{name}` must be text.")),
        };
        let needed = |name: &str| optional(name)?.ok_or(format!("`{name}` is missing."));
        Ok(match self {
            Tool::Whoami | Tool::CheckMail => None,
            Tool::Ask => {
                let options = match given.get("options") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(options) => serde_json::from_value(options.clone())
                        .map_err(|_| "`options` must be a list of texts.")?,
                };
                Some(Action::AskUser {
                    text: needed("question")?.to_owned(),
                    options,
                })
            }
            Tool::Send => Some(Action::Tell {
                to: needed("to")?.to_owned(),
                text: needed("text")?.to_owned(),
                now: given.get("now").and_then(Value::as_bool).unwrap_or(false),
            }),
            Tool::ReportDone => {
                let failed = match needed("outcome")? {
                    "success" => false,
                    "failed" => true,
                    _ => return Err("`outcome` is `success` or `failed`.".to_owned()),
                };
                let mut text = needed("did")?.to_owned();
                for (label, name) in [("Found", "found"), ("Left", "left")] {
                    if let Some(more) = optional(name)? {
                        text = format!("{text}\n{label}: {more}");
                    }
                }
                Some(if failed {
                    Action::Report {
                        text: format!("failed: {text}"),
                    }
                } else {
                    Action::Done { summary: text }
                })
            }
            // The board and card tools returned above.
            _ => None,
        })
    }
}

fn column_properties() -> Value {
    json!({
        "name": {"type": "string"},
        "meaning": {"type": "string", "description": "One line on what rests there."},
        "kind": {"type": "string", "enum": ["needs-user", "working", "review", "done"]},
    })
}

fn step_state() -> Value {
    json!({"type": "string", "enum": ["todo", "doing", "done", "skipped", "failed"]})
}

/// Where the answer to a call goes.
type Reply = oneshot::Sender<Result<String, String>>;

/// One tool call, on its way to the app.
#[derive(Clone, Debug)]
pub struct Call {
    pub token: Secret,
    /// The request's id: a repeat of it gets the first answer.
    pub id: String,
    pub tool: Tool,
    pub arguments: Value,
    reply: Arc<Mutex<Option<Reply>>>,
    /// Whose token it was when the call reached the door. If it is someone
    /// else's turn by the time the app carries it out, it is refused: a call
    /// of turn N never counts for turn N+1.
    stamp: Owner,
    /// The count when the call's connection was accepted (see `EPOCH`);
    /// `None` for a call made without the door.
    accepted: Option<u64>,
}

impl Call {
    fn new(
        token: Secret,
        id: String,
        tool: Tool,
        arguments: Value,
        stamp: Owner,
    ) -> (Self, oneshot::Receiver<Result<String, String>>) {
        let (reply, answer) = oneshot::channel();
        let call = Call {
            token,
            id,
            tool,
            arguments,
            reply: Arc::new(Mutex::new(Some(reply))),
            stamp,
            accepted: None,
        };
        (call, answer)
    }

    /// Answers a caller that still waits.
    #[cfg(test)]
    pub fn answer(&self, result: Result<String, String>) {
        if let Some(reply) = self.take_reply() {
            let _ = reply.send(result);
        }
    }

    /// The way back, once. `None` when the caller stopped waiting: such a
    /// call must not be carried out late.
    fn take_reply(&self) -> Option<Reply> {
        let mut reply = self.reply.lock().unwrap_or_else(PoisonError::into_inner);
        reply.take().filter(|reply| !reply.is_canceled())
    }
}

/// One line per call: when, who, what, and how it went. Never the token.
fn log(folder: &Path, line: &str) {
    let path = folder.join("calls.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG) {
        let _ = std::fs::rename(&path, folder.join("calls.log.old"));
    }
    let when = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    if let Ok(mut file) = std::fs::File::options()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{when} {line}");
    }
}

#[derive(Clone)]
struct Door {
    port: u16,
    folder: PathBuf,
    tokens: Tokens,
    drain: Drain,
    marks: Arc<Marks>,
    retired: Retired,
}

/// Stops the accept thread (and a mark still owed) when the server's stream
/// is dropped: the flag is set and the blocked `accept` is woken by a
/// connection to its own port.
struct Stop(Arc<Marks>, u16);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.stopped.store(true, Ordering::SeqCst);
        let _ = std::net::TcpStream::connect_timeout(
            &(Ipv4Addr::LOCALHOST, self.1).into(),
            Duration::from_millis(100),
        );
    }
}

async fn accept(listener: TcpListener, door: Door, calls: mpsc::Sender<Call>) {
    // The thread below is the only one that takes connections in, and it
    // waits in `accept` for them: an idle app costs nothing.
    if listener.set_nonblocking(false).is_err() {
        log(&door.folder, "server did not start");
        return;
    }
    let busy = Arc::new(());
    let runtime = tokio::runtime::Handle::current();
    let start = {
        let (door, runtime, busy) = (door.clone(), runtime.clone(), busy.clone());
        move |stream: std::net::TcpStream, calls: mpsc::Sender<Call>, seen: u64| {
            // A runaway client must not pile up tasks without end.
            if Arc::strong_count(&busy) > 64 {
                return;
            }
            let Ok(()) = stream.set_nonblocking(true) else {
                return;
            };
            let _inside = runtime.enter();
            let Ok(stream) = TcpStream::from_std(stream) else {
                return;
            };
            let (door, busy) = (door.clone(), busy.clone());
            runtime.spawn(async move {
                handle(stream, &door, calls, seen).await;
                drop(busy);
            });
        }
    };
    // Marks a change of a token in the queue of the door (see `Drain`). The
    // lock is held from the connect until the mark is written down, so the
    // thread cannot take the mark in before it is known as one.
    let mark = {
        let (marks, folder) = (door.marks.clone(), door.folder.clone());
        let address: std::net::SocketAddr = (Ipv4Addr::LOCALHOST, door.port).into();
        move |count: u64| {
            if write_mark(&marks, address, count, DRAIN_LIMIT) {
                return;
            }
            log(
                &folder,
                "the door was full: calls are refused until the change is marked",
            );
            let marks = marks.clone();
            let later = std::thread::Builder::new()
                .name("mcp-mark".to_owned())
                .spawn(move || mark_later(&marks, address, count));
            if later.is_err() {
                log(
                    &folder,
                    "the change could not be marked: calls stay refused",
                );
            }
        }
    };
    *door.drain.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(mark));
    // A thread of its own takes the connections in, so a busy app (or a
    // handler that is slow) cannot let the kernel's backlog fill (#363).
    let _stop = Stop(door.marks.clone(), door.port);
    let thread = {
        let (marks, calls) = (door.marks.clone(), calls.clone());
        let mut seen = EPOCH.load(Ordering::SeqCst);
        move || {
            loop {
                let accepted = listener.accept();
                if marks.stopped.load(Ordering::SeqCst) {
                    return;
                }
                let Ok((stream, peer)) = accepted else {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                marks.accepted.fetch_add(1, Ordering::SeqCst);
                let mut pending = marks.pending.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some((count, _client)) = pending.remove(&peer) {
                    // A mark: what comes after it is of the new count. A mark
                    // the full door took late may come after a later one.
                    seen = seen.max(count);
                    continue;
                }
                drop(pending);
                start(stream, calls.clone(), seen);
            }
        }
    };
    if std::thread::Builder::new()
        .name("mcp-accept".to_owned())
        .spawn(thread)
        .is_err()
    {
        log(&door.folder, "server did not start");
        return;
    }
    std::future::pending::<()>().await;
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

/// Reads one request. The error is the HTTP status to answer with.
async fn read(stream: &mut TcpStream, max_body: usize) -> Result<Request, u16> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut scanned = 0;
    let head_end = loop {
        // Recheck only the overlap when a header arrives in small pieces.
        if let Some(at) = data[scanned..].windows(4).position(|w| w == b"\r\n\r\n") {
            if scanned + at > MAX_HEAD {
                return Err(431);
            }
            break scanned + at;
        }
        scanned = data.len().saturating_sub(3);
        if scanned > MAX_HEAD {
            return Err(431);
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(400),
            Ok(n) => data.extend_from_slice(&chunk[..n]),
        }
    };
    let head = std::str::from_utf8(&data[..head_end]).map_err(|_| 400u16)?;
    let mut lines = head.split("\r\n");
    let line = lines.next().unwrap_or_default();
    if line.contains(['\r', '\n']) {
        return Err(400);
    }
    let mut first = line.split(' ');
    let (Some(method), Some(path)) = (first.next(), first.next()) else {
        return Err(400);
    };
    let (method, path) = (method.to_owned(), path.to_owned());
    let mut headers = HashMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        // Reject folded lines, bare line breaks and ambiguous field names.
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || value.bytes().any(|b| b.is_ascii_control() && b != b'\t')
        {
            return Err(400);
        }
        let name = name.to_ascii_lowercase();
        // Two of one kind could be read two ways.
        if headers
            .insert(name, value.trim_matches([' ', '\t']).to_owned())
            .is_some()
        {
            return Err(400);
        }
    }
    if headers.contains_key("transfer-encoding") {
        return Err(411);
    }
    let length = match headers.get("content-length") {
        Some(text) if text.bytes().all(|b| b.is_ascii_digit()) => {
            text.parse::<usize>().map_err(|_| 400u16)?
        }
        Some(_) => return Err(400),
        None => 0,
    };
    if length > max_body {
        return Err(413);
    }
    let mut body = data.split_off(head_end + 4);
    while body.len() < length {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(400),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(length);
    Ok(Request {
        method,
        path,
        headers,
        body,
    })
}

async fn handle(mut stream: TcpStream, door: &Door, calls: mpsc::Sender<Call>, seen: u64) {
    let (status, body) = match timeout(READ_LIMIT, read(&mut stream, MAX_BODY)).await {
        Ok(Ok(request)) => answer(&request, door, calls, seen).await,
        Ok(Err(status)) => (status, None),
        Err(_) => (408, None),
    };
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        _ => "Refused",
    };
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let allow = if status == 405 { "Allow: POST\r\n" } else { "" };
    let reply = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{allow}\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Checks who is asking and answers: the HTTP status and the JSON reply.
async fn answer(
    request: &Request,
    door: &Door,
    calls: mpsc::Sender<Call>,
    seen: u64,
) -> (u16, Option<Value>) {
    let local = [
        format!("127.0.0.1:{}", door.port),
        format!("localhost:{}", door.port),
    ];
    let header = |name: &str| request.headers.get(name).map(String::as_str);
    // A web page in a browser can reach loopback; it must not get in.
    let own_host = header("host").is_some_and(|h| local.iter().any(|l| l == h));
    let own_origin = header("origin").is_none_or(|origin| {
        let host = origin.strip_prefix("http://");
        host.is_some_and(|h| local.iter().any(|l| l == h))
    });
    if !own_host || !own_origin {
        log(&door.folder, "refused: foreign host or origin");
        return (403, None);
    }
    if request.path != "/mcp" {
        return (404, None);
    }
    let token = header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(|token| Secret(token.to_owned()))
        .filter(|token| lock(&door.tokens).contains_key(token));
    let Some(token) = token else {
        if let Some(reply) = too_late(request, door) {
            log(&door.folder, "refused: a call with an ended turn's token");
            return (200, Some(reply));
        }
        log(&door.folder, "refused: no valid token");
        return (401, None);
    };
    if request.method != "POST" {
        return (405, None);
    }
    let Ok(message) = serde_json::from_slice::<Value>(&request.body) else {
        return (400, Some(failure(Value::Null, -32700, "Not valid JSON.")));
    };
    let Some(method) = message["method"].as_str() else {
        return (
            400,
            Some(failure(Value::Null, -32600, "Not a single request.")),
        );
    };
    // A notification wants no answer.
    let Some(id) = message.get("id").cloned() else {
        return (202, None);
    };
    let params = &message["params"];
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": NAME, "version": env!("CARGO_PKG_VERSION")},
        })),
        "ping" => Ok(json!({})),
        // Only what the role may call; the app checks again for each call.
        "tools/list" => {
            let role = lock(&door.tokens)
                .get_mut(&token)
                .map(|(_, role, listed, _)| {
                    *listed = true;
                    role.clone()
                });
            let tools = role.as_ref().map(listed).unwrap_or_default();
            Ok(json!({"tools": tools}))
        }
        "tools/call" => call(params, token, id.to_string(), calls, &door.tokens, seen).await,
        _ => Err((-32601, "Method not found.".to_owned())),
    };
    let reply = match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, why)) => failure(id, code, &why),
    };
    (200, Some(reply))
}

/// The plain answer to a tool call with the token of a turn that ended
/// (#363); `None` for anything else, which is refused as unknown.
fn too_late(request: &Request, door: &Door) -> Option<Value> {
    let token = request
        .headers
        .get("authorization")?
        .strip_prefix("Bearer ")?;
    if request.method != "POST" {
        return None;
    }
    let print = fingerprint(token);
    let retired = door.retired.lock().unwrap_or_else(PoisonError::into_inner);
    if !retired.contains(&print) {
        return None;
    }
    drop(retired);
    let message = serde_json::from_slice::<Value>(&request.body).ok()?;
    if message["method"].as_str() != Some("tools/call") {
        return None;
    }
    let id = message.get("id")?.clone();
    Some(json!({"jsonrpc": "2.0", "id": id, "result": outcome(Err(OVER.to_owned()))}))
}

/// The tools a role is shown: only those it may call, and only the
/// arguments it can use. Every listed token is paid for on every turn, so a
/// worker is not shown `card` (it is always its own) or `send`'s `now` (only
/// honoured from above). It may still pass them.
pub fn listed(role: &Role) -> Vec<Value> {
    Tool::ALL
        .into_iter()
        .filter(|tool| tool.may(role).is_ok())
        .map(|tool| {
            let mut listing = tool.listing();
            let schema = &mut listing["inputSchema"];
            if matches!(role, Role::Worker { .. }) {
                let properties = schema["properties"].as_object_mut().unwrap();
                properties.remove("card");
                if tool == Tool::Send {
                    properties.remove("now");
                }
            } else if schema["properties"].get("card").is_some() && tool != Tool::NoteDecision {
                // Only a worker has an implicit card (card_design::card_for).
                // A decision is about the thread's card, or about no card.
                let required = schema["required"].as_array_mut().unwrap();
                if !required.iter().any(|key| key == "card") {
                    required.push(json!("card"));
                }
            }
            listing
        })
        .collect()
}

fn failure(id: Value, code: i64, why: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": why}})
}

/// Hands a tool call to the app and waits for its answer.
async fn call(
    params: &Value,
    token: Secret,
    id: String,
    mut calls: mpsc::Sender<Call>,
    tokens: &Tokens,
    seen: u64,
) -> Result<Value, (i64, String)> {
    // Between the turns of a live session the token lists tools but acts
    // on nothing.
    // A connection accepted before the token's last bind is from an earlier
    // turn, even if it was read after the bind.
    let stamp = lock(tokens)
        .get(&token)
        .filter(|(.., changed)| *changed <= seen)
        .map(|(owner, ..)| *owner);
    let Some(stamp) = stamp.filter(|owner| owner.turn != IDLE) else {
        return Ok(outcome(Err(OVER.to_owned())));
    };
    let name = params["name"].as_str().unwrap_or_default();
    let Some(tool) = Tool::named(name) else {
        return Err((-32602, "There is no such tool.".to_owned()));
    };
    let arguments = match &params["arguments"] {
        Value::Null => json!({}),
        other => other.clone(),
    };
    if !arguments.is_object() {
        return Ok(outcome(Err("`arguments` must be an object.".to_owned())));
    }
    let (mut call, answer) = Call::new(token, id, tool, arguments, stamp);
    call.accepted = Some(seen);
    let busy = || Err("Sugento is busy. Nothing was done; call again.".to_owned());
    let result = timeout(ANSWER_LIMIT, async {
        calls.send(call).await.ok()?;
        answer.await.ok()
    });
    Ok(outcome(result.await.ok().flatten().unwrap_or_else(busy)))
}

fn outcome(result: Result<String, String>) -> Value {
    let failed = result.is_err();
    let text = result.unwrap_or_else(|why| why);
    json!({"content": [{"type": "text", "text": text}], "isError": failed})
}

/// Who the caller is, as `whoami` tells it.
fn whoami(project: &Project, caller: &Caller) -> Value {
    let (role, repo, card) = match caller.role {
        Role::Chief => ("orchestrator", None, None),
        Role::Lead { repo } => ("team lead", Some(repo), None),
        Role::Worker { repo, card } => ("worker", Some(repo), Some(card)),
    };
    json!({
        "address": project.agent(caller.agent).map(|a| &a.name),
        "role": role,
        "project": project.name,
        "repo": repo.and_then(|r| project.repos.get(r)).map(|r| &r.name),
        "card": card,
    })
}

impl crate::App {
    /// Carries out a tool call and answers it, after what it did is saved.
    pub(crate) fn on_call(&mut self, call: Call) -> Task<crate::Message> {
        let Some(reply) = call.take_reply() else {
            return Task::none();
        };
        let (who, result, task) = self.carry_out(&call);
        if let Some(server) = &self.mcp {
            let how = match &result {
                Ok(_) => "ok".to_owned(),
                Err(why) => format!("refused: {why}"),
            };
            server.log(&format!("{who} {} {how}", call.tool.name()));
        }
        let _ = reply.send(result);
        task
    }

    /// The caller's name for the log, the answer, and the work the call
    /// started. Everything is checked here, when it happens, not only when
    /// the request came in.
    fn carry_out(&mut self, call: &Call) -> (String, Result<String, String>, Task<crate::Message>) {
        let refuse = |who: &str, why: &str| (who.to_owned(), Err(why.to_owned()), Task::none());
        let over = || refuse("?", OVER);
        let owner = self.mcp.as_ref().and_then(|s| s.owner(&call.token));
        let Some(owner) = owner else {
            return over();
        };
        // Taken in by an earlier turn, finished in a later one: refused.
        if call.stamp != owner {
            return over();
        }
        // The token changed after the call's connection was accepted.
        let stale = call.accepted.is_some_and(|seen| {
            self.mcp
                .as_ref()
                .is_none_or(|s| s.changed_since(&call.token, seen))
        });
        if stale {
            return over();
        }
        let key = (owner.project, owner.agent);
        self.sync_connected(key);
        let Some(turn) = self.turns.get(&key).filter(|t| t.number == owner.turn) else {
            return over();
        };
        let Some(project) = self.state.projects.get(owner.project) else {
            return over();
        };
        let Some(agent) = project.agent(owner.agent) else {
            return over();
        };
        let who = agent.name.clone();
        if agent.stopped_by_user {
            return refuse(&who, "The user stopped you, so nothing was done.");
        }
        let Some(caller) = Caller::of(owner.project, project, owner.agent) else {
            return over();
        };
        // The block is carried out instead.
        if !turn.connected {
            let why = "Sugento's tools are not connected in this turn; use the `sugento` block.";
            return refuse(&who, why);
        }
        // The id alone is not enough: a client that reconnects counts again.
        let request = format!("{} {} {}", call.id, call.tool.name(), call.arguments);
        if let Some(first) = turn.answers.get(&request) {
            return (who, first.clone(), Task::none());
        }
        if let Err(why) = call.tool.may(&caller.role) {
            return refuse(&who, why);
        }
        let action = match call.tool.action(&call.arguments) {
            Ok(action) => action,
            Err(why) => return refuse(&who, &why),
        };
        if call.tool == Tool::CheckMail {
            let (result, task) = self.read_mail(key);
            if let Some(turn) = self.turns.get_mut(&key) {
                turn.answers.insert(request, result.clone());
            }
            return (who, result, task);
        }
        let Some(action) = action else {
            return (who, Ok(whoami(project, &caller).to_string()), Task::none());
        };
        // A task is done once; a second `done` would tell the lead again.
        if let (Action::Done { .. }, Role::Worker { card, .. }) = (&action, &caller.role)
            && project.cards.iter().any(|c| c.id == *card && c.done)
        {
            return (who, Ok("Already recorded.".to_owned()), Task::none());
        }
        let wanted = action.clone();
        let (result, task) = match self.apply_action(&caller, action) {
            Ok(crate::Applied(started, said)) => {
                let changed = self.after_change(owner.project);
                let task = Task::batch(started.into_iter().chain([changed]));
                let result = if self.save_failed.get() {
                    Err("It was done, but could not be saved. Do not repeat it.".to_owned())
                } else if call.tool == Tool::Ask {
                    Ok("Asked. The answer will arrive as a message.".to_owned())
                } else if let Some(said) = said {
                    Ok(format!("Done. {said}"))
                } else {
                    Ok("Done.".to_owned())
                };
                if let Some(turn) = self.turns.get_mut(&key) {
                    turn.used.push(wanted);
                    turn.answers.insert(request, result.clone());
                }
                (result, task)
            }
            Err(refused) => (Err(refused.why), Task::none()),
        };
        (who, result, task)
    }

    /// Hands the waiting messages to the turn that is running.
    fn read_mail(
        &mut self,
        (pi, id): (usize, AgentId),
    ) -> (Result<String, String>, Task<crate::Message>) {
        let project = &mut self.state.projects[pi];
        let Some(index) = project.agents.iter().position(|a| a.id == id) else {
            return (Ok("No new messages.".to_owned()), Task::none());
        };
        let inbox = std::mem::take(&mut project.agents[index].inbox);
        let agent = &project.agents[index];
        // Match the prompt's chat, even if a new report moved reply_thread.
        // Other chats need their reports as mail, since deltas omit them.
        let (mail, waiting): (Vec<_>, Vec<_>) = inbox.into_iter().partition(|line| {
            agent.role != Role::Chief
                || crate::thread_brief::thread_of(project, agent, line) == agent.cut_thread
        });
        let agent = &mut project.agents[index];
        agent.inbox = waiting.into();
        if mail.is_empty() {
            return (Ok("No new messages.".to_owned()), Task::none());
        }
        // So a reply can name what it answers.
        let ids = agent.mail_ids(mail.iter());
        agent.turn_mail.extend(ids);
        agent.reading.extend(mail.iter().cloned());
        let task = self.after_change(pi);
        (Ok(mail.join("\n\n")), task)
    }
}

#[cfg(test)]
mod tests;
