//! The glossary: how internal names read on screen.
//!
//! - Orchestrator: the one agent you talk to.
//! - Team lead: runs the workers of one repo.
//! - Worker: does one task.
//! - A model reads like its product name: "Sonnet 5.5" on a chip,
//!   "Claude Sonnet 5.5" in full.

use crate::model::{Kind, ModelSpec, Provider};
use crate::setup::{Fix, PUBLISH, RepoCheck, Tool, ToolState};

/// What each short Claude name runs today. The CLI moves them to newer
/// models by itself, so update this list when it does.
const CLAUDE_MODELS: [(&str, &str); 4] = [
    ("fable", "Fable 5.2"),
    ("opus", "Opus 5.5"),
    ("sonnet", "Sonnet 5.5"),
    ("haiku", "Haiku 5.5"),
];

/// A card's foot while its worker runs and the live line above already says
/// what it does.
pub const WORKING: &str = "Working";

/// A time under a minute, where "0s" would read as a broken timer.
pub const JUST_NOW: &str = "just now";

/// The name of a tool.
pub fn tool(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude",
        Provider::Codex => "Codex",
        Provider::Gemini => "Gemini",
    }
}

/// The initial that stands for a tool whose company allows its logo only
/// with approval first (Anthropic, Google). See `icons::brand`.
pub fn initial(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "C",
        Provider::Codex => "Cx",
        Provider::Gemini => "G",
    }
}

/// The short name of a model, for next to its tool's initial:
/// `claude:sonnet` is "Sonnet 5.5".
pub fn model(spec: &ModelSpec) -> String {
    let model = spec.model.as_str();
    if model.is_empty() {
        return tool(spec.provider).to_owned();
    }
    match spec.provider {
        Provider::Claude => {
            if let Some((_, name)) = CLAUDE_MODELS.iter().find(|(short, _)| *short == model) {
                return (*name).to_owned();
            }
            // A full id, such as `claude-opus-5-5`, perhaps with a date.
            let Some(id) = model.strip_prefix("claude-") else {
                return model.to_owned();
            };
            // The family and the version come in either order:
            // `opus-5-5` and `3-5-sonnet`. A date is too long for either.
            let digits = |p: &str| p.chars().all(|c| c.is_ascii_digit());
            let Some(family) = id.split('-').find(|p| !p.is_empty() && !digits(p)) else {
                return model.to_owned();
            };
            let version: Vec<&str> = id
                .split('-')
                .filter(|p| p.len() < 3 && !p.is_empty() && digits(p))
                .collect();
            format!("{} {}", capital(family), version.join("."))
                .trim()
                .to_owned()
        }
        // "Pro" alone says nothing.
        Provider::Gemini if model.chars().all(char::is_alphabetic) => {
            format!("Gemini {}", capital(model))
        }
        Provider::Codex => match model.strip_prefix("gpt-") {
            Some(version) => format!("GPT-{version}"),
            None => model.to_owned(),
        },
        Provider::Gemini => model.to_owned(),
    }
}

/// The name with its tool, for where there is no initial: "Claude Sonnet 5.5".
pub fn full_model(spec: &ModelSpec) -> String {
    let short = model(spec);
    let tool = tool(spec.provider);
    if short.starts_with(tool) {
        short
    } else {
        format!("{tool} {short}")
    }
}

/// An agent's internal name (`chief`, `lead:web`, `worker:15`) for reading.
pub fn agent(name: &str) -> String {
    if name == "chief" {
        "Orchestrator".to_owned()
    } else if name == "lead" {
        "Team lead".to_owned()
    } else if let Some(repo) = name.strip_prefix("lead:") {
        format!("{repo} team lead")
    } else if let Some(number) = name.strip_prefix("worker:") {
        format!("Worker {number}")
    } else {
        name.to_owned()
    }
}

/// Who takes over after reminders go unanswered.
pub fn acts_next(name: &str) -> String {
    let who = agent(name);
    if name == "lead" || name.starts_with("lead:") {
        format!("The {who} acts next")
    } else {
        format!("{} acts next", capital(&who))
    }
}

/// An agent's internal name for a chat header, where the role comes first:
/// "Team lead · web".
pub fn speaker(name: &str) -> String {
    match name.strip_prefix("lead:") {
        Some(repo) => format!("Team lead · {repo}"),
        None => agent(name),
    }
}

/// The chip under a reply that sent mail to `to`: "sent to the api team lead".
pub fn sent_to(to: &str) -> String {
    let to = to.trim();
    if to == "chief" {
        "sent to the orchestrator".to_owned()
    } else if to == "lead" {
        "sent to the team lead".to_owned()
    } else if to.starts_with("lead:") {
        format!("sent to the {}", agent(to))
    } else {
        format!("sent to {}", agent(to))
    }
}

/// An action chip as the screen shows it. Chips are saved with the chat, and
/// older versions saved the address itself (`told lead:web`).
pub fn chip(saved: &str) -> String {
    if let Some(title) = saved.strip_prefix("started worker: ") {
        return format!("Started a worker for {title}");
    }
    match saved.strip_prefix("told ") {
        Some(to) => capital(&sent_to(to)),
        None => capital(saved),
    }
}

/// The keys under the message box while the agent works. Short, so the
/// Stop and Send buttons keep their room; the first Esc says how to stop.
pub const BUSY_KEYS: &str = "Enter: send now  ·  Queue: later";
/// Under the message box while a quote is over it.
pub fn quote_keys() -> String {
    let m = crate::shortcuts::modifier();
    format!("{m}+R: earlier reply  ·  Backspace: remove")
}

/// Composer shortcut in the F1 list.
pub const QUOTE_HELP: &str =
    "In the message box, quote the latest reply. Press again for an older one.";

/// People and actions in a message header.
pub const YOU: &str = "You";
pub const APP_NAME: &str = "Sugento";
pub const MOVE_TO_CARD: &str = "Move to card…";

/// The "Move to card…" picker: its title, search box, empty list and keys.
pub const MOVE_TITLE: &str = "Move this message to a card";
pub const MOVE_SEARCH: &str = "Find an open card by name or number";
pub const MOVE_NONE: &str = "No open card matches. Try fewer letters.";
pub const MOVE_KEYS_PICK: &str = "to pick";
pub const MOVE_KEYS_MOVE: &str = "to move";
pub const MOVE_KEYS_CANCEL: &str = "to cancel";
pub const CANCEL: &str = "Cancel";

/// How many open cards the "Move to card…" picker found.
pub fn open_cards(count: usize) -> String {
    match count {
        1 => "1 open card".to_owned(),
        n => format!("{n} open cards"),
    }
}
pub const SHOW_MORE: &str = "Show more";
pub const COPY: &str = "Copy";
/// The Copy button of a code block, and what it says after a press.
pub const COPY_CODE: &str = "Copy code";
pub const COPIED: &str = "Copied";
/// Shown when a link of a message could not be opened.
pub const OPEN_FAILED: &str = "Could not open the browser.";

/// After the link buttons of a block, how many more links it holds.
pub fn more_links(count: usize) -> String {
    if count == 1 {
        "+1 more link".to_owned()
    } else {
        format!("+{count} more links")
    }
}

/// The button over a chat that is scrolled up, with nothing new below.
pub const JUMP_TO_LATEST: &str = "Jump to latest";

/// The same button once messages came in below: it says how many.
pub fn new_messages(count: usize) -> String {
    match count {
        1 => "1 new message".to_owned(),
        n => format!("{n} new messages"),
    }
}

pub fn recipient(name: &str) -> String {
    format!("→ {name}")
}

pub fn image_number(number: usize) -> String {
    format!("Image {number}")
}

/// Shown in the message box while a pasted image is read and saved.
pub const ADDING_IMAGE: &str = "Adding image…";

/// Send was pressed while a pasted image is still being added.
pub const WAIT_FOR_IMAGE: &str = "Wait a moment: the image is still being added.";

/// The data could not be written to the disk; the app keeps trying (#525).
pub const SAVE_FAILED: &str =
    "Could not save your changes to disk. Sugento keeps trying; nothing is lost while it runs.";

/// A paste found the clipboard in use by another program.
pub const CLIPBOARD_BUSY: &str = "Could not read the image: the clipboard is busy. Try again.";

/// A pasted image that cannot be used.
pub const IMAGE_UNREADABLE: &str = "Could not add that image. Copy it again and try once more.";

/// A pasted image that could not be written to the data folder.
pub fn image_not_saved(reason: &str) -> String {
    format!("Could not save the image: {reason}")
}

/// The Quote button of a message.
pub const QUOTE: &str = "Quote";

/// The Quote button of a message, when part of its words is selected.
pub const QUOTE_SELECTION: &str = "Quote selection";

/// The button on the agent's last answer that asks for it again (#34).
pub const RETRY_ANSWER: &str = "Retry";
/// Why Retry is off while the agent works.
pub const RETRY_BUSY: &str = "Wait until the agent is done to ask again";
/// The button on the user's last message that puts it back in the box (#18).
pub const EDIT_MESSAGE: &str = "Edit";
/// Why Edit did nothing: the box holds something the user wrote.
pub const EDIT_BOX_BUSY: &str = "Send or clear what you typed first.";
/// Edit could not read an image file again.
pub const EDIT_IMAGES_GONE: &str = "Some images could not be found again.";
/// An answer the user asked for again, folded above the new one.
pub const EARLIER_ANSWER: &str = "Earlier answer";

/// Live sessions take Enter next even after a failure. Queue waits for success.
pub const LIVE_KEYS: &str = "Enter: next  ·  Queue: after success";

/// A task whose work folder is gone, in short (cards, the chat header).
pub const CLOSED: &str = "Ended: its work folder was deleted";

/// The same, with the way back.
pub const CLOSED_RETRY: &str = "Ended: its work folder was deleted. Retry starts it again.";

/// The card popup asks once before it removes a card.
pub const REMOVE_ASK: &str = "Remove this card?";
/// The same, for a card with an issue: removing the card leaves the issue.
pub const REMOVE_ASK_ISSUE: &str = "Remove this card? The issue stays on GitHub.";

/// What an agent that waits for nothing is, on the map.
pub const READY: &str = "ready";

// ------------------------------------------------- archived card threads

/// The collapsed group of the threads of closed cards, in the thread list.
pub const ARCHIVED: &str = "Archived";

pub fn archived_count(count: usize) -> String {
    format!("({count})")
}

/// A closed card's thread, in the Ctrl+K search.
pub const ARCHIVED_THREAD: &str = "Archived thread";

/// What Enter does on a thread in the Ctrl+K search.
pub const OPEN_THREAD: &str = "Open thread";

/// The one quiet line in General when a card closes and its thread is
/// archived: "Login page: merged". A click opens the thread.
pub fn thread_closed(title: &str, card: &crate::model::Card) -> String {
    let title: String = title.chars().take(80).collect();
    format!("{title}: {}", thread_outcome(card))
}

pub fn thread_outcome(card: &crate::model::Card) -> &'static str {
    use crate::card_tools::Outcome;
    match card.marks.ended.as_ref().map(|e| e.outcome) {
        _ if card.closed => "closed",
        _ if card.merged => "merged",
        Some(Outcome::Success) => "done",
        Some(Outcome::Cancelled) => "cancelled",
        Some(Outcome::Failed) => "failed",
        None => "closed",
    }
}

// ------------------------------------------------- the bar above the board
//
// Short names show on the buttons in a wide window; the longer words show
// on hover at every width.

pub const PROJECTS: &str = "Projects";
pub const SHOW_PROJECTS: &str = "Show the projects";
pub const HIDE_PROJECTS: &str = "Hide the projects";
pub const BOARD: &str = "Board";
pub const SHOW_BOARD: &str = "Show the board";
pub const PLAN: &str = "Plan";
pub const SHOW_PLAN: &str = "Show the plan and issues";
pub const ALL_REPOS: &str = "All repos";
pub const FIRST_REPOS: &str = "First 3 repos";
pub const PICK_REPOS: &str = "Which repos the board shows";
pub const FIND: &str = "Find";
pub const FIND_HINT: &str = "Find a project, task, agent or action";
pub const NEXT_HINT: &str = "Next thing that needs you";

/// The search bar over a chat (#36).
pub const SEARCH_CHAT: &str = "Search this chat";
pub const SEARCH_EVERY_THREAD: &str = "All threads";
pub const SEARCH_EVERY_THREAD_TIP: &str = "Also search the other threads of this chat";
pub const SEARCH_NONE: &str = "No matches";
pub const SEARCH_OLDER: &str = "Previous match (Shift+Enter or Up)";
pub const SEARCH_NEWER: &str = "Next match (Enter or Down)";
pub const SEARCH_CLOSE: &str = "Close the search (Esc)";
pub const SEARCH_HELP: &str = "Search the open chat. Enter and Shift+Enter go through the matches.";

/// Which match of how many the chat search is on: "3 of 12".
pub fn search_count(at: usize, of: usize) -> String {
    format!("{at} of {of}")
}
pub const MAP: &str = "Map";
pub const SHOW_MAP: &str = "Show the team map";
pub const HIDE_MAP: &str = "Hide the team map: plain board";
pub const FIT: &str = "Fit";
pub const FIT_BOARD: &str = "Fit the boards in the window";
pub const REFRESH: &str = "Refresh";
pub const SETTINGS: &str = "Settings";
pub const PROJECT_SETTINGS: &str = "Project settings";
pub const CHAT: &str = "Chat";
pub const SHOW_CHAT: &str = "Show the chat";
pub const HIDE_CHAT: &str = "Hide the chat";
/// The card popup's way into the orchestrator's thread about that card.
pub const TALK_ABOUT_CARD: &str = "Talk about this card";
/// A thread or card waits for the user's answer.
pub const NEEDS_YOU: &str = "Needs you";
/// Plan page filters: only issues a worker is on, and closed issues too.
pub const HAS_WORKER: &str = "Has a worker";
pub const SHOW_CLOSED: &str = "Show closed";
pub const CLEAR_FILTERS: &str = "Clear filters";
pub const THREAD_GENERAL: &str = "General";
pub const KEY_UP: &str = "Up";
pub const KEY_DOWN: &str = "Down";
pub const KEY_ENTER: &str = "Enter";
pub const KEY_ESC: &str = "Esc";

/// A hover text with the keys that do the same: "Project settings (Ctrl+,)".
pub fn with_keys(what: &str, keys: &str) -> String {
    format!("{what} ({keys})")
}

/// A project that waits for the user, on hover: "Acme Store: 2 need you".
pub fn needs_you(project: &str, count: usize) -> String {
    format!(
        "{project}: {count} {}",
        if count == 1 { "needs you" } else { "need you" }
    )
}

/// A team lead on the map while its workers work: "3 working".
pub fn workers_working(count: usize) -> String {
    format!("{count} working")
}

/// How many open tasks a team lead has: "11 tasks".
pub fn tasks(count: usize) -> String {
    format!("{count} {}", if count == 1 { "task" } else { "tasks" })
}

/// The link under the status strip above the chat that shows the rest of
/// what needs the user: "+4 more".
pub fn more(count: usize) -> String {
    format!("+{count} more")
}

/// The same link once the whole list shows.
pub const FEWER: &str = "Show less";

// ------------------------------------------------- a turn's changed files

/// The title of the block after a worker's turn that changed files (#97).
pub const CHANGED_FILES: &str = "Changed files";
/// A file git has no lines for, such as an image.
pub const BINARY: &str = "binary";
/// The open diff of a binary file.
pub const BINARY_DIFF: &str = "Binary file: there are no lines to show.";
/// While git reads a file's diff.
pub const DIFF_LOADING: &str = "Loading the changes…";
/// The worker's folder was removed, so its diffs cannot be read any more.
pub const FOLDER_GONE: &str =
    "Folder gone: the worker's folder was removed, so this diff cannot be shown.";
/// The folder no longer differs in that file.
pub const DIFF_SAME: &str = "No changes now: the file is back as it was.";
/// Over the diff of a turn that left its work uncommitted.
pub const DIFF_AS_NOW: &str = "Shows the file as it is in the folder now.";
/// Hover tip on a file of the list.
pub const OPEN_DIFF: &str = "Show or hide the changes of this file";

/// The line in the chat that stands for the block, also what Copy copies:
/// "Changed 3 files: +42 −7".
pub fn changed_files(files: usize, added: u64, removed: u64) -> String {
    let noun = if files == 1 { "file" } else { "files" };
    format!("Changed {files} {noun}: +{added} −{removed}")
}

/// How many files, beside the block's title: "3 files".
pub fn file_count(files: usize) -> String {
    format!("{files} {}", if files == 1 { "file" } else { "files" })
}

/// Under the list, when a turn changed more files than it keeps.
pub fn more_files(count: usize) -> String {
    let noun = if count == 1 { "file" } else { "files" };
    format!("and {count} more {noun}")
}

/// The button under a long diff that shows the rest.
pub fn show_all_lines(total: usize) -> String {
    format!("Show all {total} lines")
}

/// Under a diff too long to show all of.
pub fn lines_left_out(count: usize) -> String {
    format!("{count} more lines are too many to show here.")
}

/// A diff git could not read.
pub fn diff_failed(why: &str) -> String {
    let why = why.lines().next().unwrap_or_default();
    format!("Could not read the changes: {why}")
}

// ------------------------------------------------------------ empty states
//
// Each empty place says what is missing in one sentence and offers the one
// next step as a button, so a new user never reaches a dead end.

/// Compact warning in the model picker.
pub fn tool_warning(tool: &Tool) -> String {
    match &tool.state {
        ToolState::Missing => format!("{MISSING}. Run {}", tool.install),
        ToolState::SignedOut => format!("{SIGNED_OUT}. Run {}", tool.sign_in),
        ToolState::Checking => CHECKING.to_owned(),
        ToolState::Ready(_) => String::new(),
    }
}

/// How to fix a tool that cannot be used yet; `None` when it is fine or
/// still being checked.
pub fn tool_fix(tool: &Tool) -> Option<Fix> {
    let npm = tool.install.starts_with("npm ");
    match &tool.state {
        ToolState::Ready(_) | ToolState::Checking => None,
        ToolState::Missing => Some(Fix {
            problem: if tool.required {
                format!("{} is not installed. Sugento needs it.", tool.name)
            } else {
                format!(
                    "{} is not installed. You need only one agent tool.",
                    tool.name
                )
            },
            step: if npm {
                "Install Node.js from nodejs.org if needed, run this in a terminal, then press Check again."
            } else {
                "Run this in a terminal, then press Check again."
            }
            .to_owned(),
            command: Some(tool.install.to_owned()),
        }),
        ToolState::SignedOut => Some(Fix {
            problem: format!("{} is installed, but you are not signed in.", tool.name),
            step: "Run this in a terminal and follow its steps, then press Check again.".to_owned(),
            command: (!tool.sign_in.is_empty()).then(|| tool.sign_in.to_owned()),
        }),
    }
}

/// How to fix a repo folder that cannot be used; `None` when it is fine
/// or nothing is typed yet.
pub fn repo_fix(check: &RepoCheck) -> Option<Fix> {
    let pick = "Pick the folder you cloned from GitHub.".to_owned();
    match check {
        RepoCheck::Empty | RepoCheck::Good(_) => None,
        RepoCheck::Missing => Some(Fix {
            problem: "There is no folder at this path.".to_owned(),
            step: pick,
            command: None,
        }),
        RepoCheck::NotGit => Some(Fix {
            problem: "This folder isn't a Git repo.".to_owned(),
            step: pick,
            command: None,
        }),
        RepoCheck::NoGithub => Some(Fix {
            problem:
                "No GitHub remote was found. Issues and pull requests need GitHub."
                    .to_owned(),
            step: "To create a new private GitHub repo and push your commits, run this inside the folder, then press Check again."
                .to_owned(),
            command: Some(PUBLISH.to_owned()),
        }),
    }
}

pub const COPY_COMMAND: &str = "Copy";
pub const RECHECK: &str = "Check again";
pub const PICK_AGAIN: &str = "Pick another folder";
pub const INSTALLED: &str = "Installed";
pub const SIGNED_IN: &str = "Signed in";
pub const SIGNED_OUT: &str = "Not signed in";
pub const MISSING: &str = "Not installed";
pub const FIX_TOOLS: &str = "Fix the marked items, then press Check again.";
pub const CONTINUE_ANYWAY: &str = "Continue anyway";
pub const CREATE_START: &str = "Create and start";
pub const CREATE_ONLY: &str = "Create without a task";
pub const MISSING_FOLDER: &str = "One of the folders does not exist. Fix it above to go on.";
pub const NOT_GIT: &str = "One of the folders isn't a Git repo. Fix it above to go on.";
pub const NEED_FOLDER: &str = "Pick the folder you cloned from GitHub to go on.";
pub const CHECKING: &str = "Checking…";
pub const NAME_REQUIRED: &str = "Give the project a name to go on.";

/// First tasks for a new project. The first is the default: it is safe on
/// any repo and shows what the team can do.
pub const STARTERS: [&str; 3] = [
    "Read the repos and tell me what this project is and what state it is in.",
    "List the open GitHub issues and propose a plan to close the top three.",
    "Find the three riskiest bugs and open an issue for each.",
];

/// A project without repos.
pub const NO_REPOS: &str =
    "Add a folder you cloned from GitHub to give this project its first repo.";
pub const ADD_REPO: &str = "Add a repo";

/// A new project: no columns and no tasks yet.
pub const START_HERE: &str = "Start here";
pub const START_SAYS: &str =
    "Pick a task to put it in the chat box, then press Enter to send it to the orchestrator.";
pub const KEEP_DRAFT: &str = "Send or clear your draft before choosing a suggestion.";
pub const DEFAULT_TASK: &str = "Create and start will send the first task below.";
pub const OTHER_TASKS: &str = "Or choose a task below";

/// A board with columns but no tasks.
pub const NO_TASKS: &str = "No tasks yet.";
pub const ASK_FIRST: &str = "Ask for a first task";

/// What the board's button asks for a repo without tasks.
pub fn first_task_for(repo: Option<&str>) -> String {
    match repo {
        Some(name) => format!("Find the most useful first task in the {name} repo and start it."),
        None => "Find the most useful first task for this project and start it.".to_owned(),
    }
}

/// Only an empty work column offers to start work. Other columns ask for status.
pub fn lane_step(kind: crate::model::Kind, repo: Option<&str>) -> (&'static str, String) {
    use crate::model::Kind;
    let scope = repo.map_or_else(
        || "this project".to_owned(),
        |name| format!("the {name} repo"),
    );
    match kind {
        Kind::Working => (
            "Start the next task",
            format!("Start the next most useful task in {scope}."),
        ),
        Kind::NeedsYou | Kind::InReview | Kind::Ready | Kind::Shipped => (
            "Ask for an update",
            format!(
                "Give me a short update on {scope}. What is running, what is waiting, and what is next?"
            ),
        ),
    }
}

/// The orchestrator's chat before the first message.
pub const CHAT_START: &str = "Tell the orchestrator what you want the team to do.";
/// The chat of a team lead or a worker before the first message.
pub const CHAT_AGENT: &str = "Write below to talk to this agent directly.";
pub const ASK_STATUS: &str = "Ask what it is doing";
pub const STATUS_PROMPT: &str = "What are you working on, and what is next?";
/// Under an empty chat's button: the words it puts in the box.
pub fn puts(words: &str) -> String {
    format!("Puts this in the box: \u{201c}{words}\u{201d}")
}

/// Where a setting applies to every project, not only the open one.
pub const ALL_PROJECTS: &str = "All projects";

/// A repo's worker limit when its team lead decides.
pub const AUTO_WORKERS: &str = "Auto (team lead decides)";

pub const FREE_UP: &str = "Free up";

/// The project brief in Settings: what every chat with the orchestrator is
/// told.
pub const PROJECT_BRIEF: &str = "PROJECT BRIEF";
pub const PROJECT_GOAL: &str = "Project goal";
pub const GOAL_HELP: &str =
    "What the project is for, in one or two lines. Every chat with the orchestrator is told it.";
pub const GOAL_HINT: &str = "For example: a shop app people can pay in";
pub const DECISIONS_MADE: &str = "Decisions made";
pub const DECISIONS_HELP: &str = "Decided in your chats, newest last. Every chat is told each one once. Only the newest 12 are kept. Your changes win.";
pub const NO_DECISIONS: &str =
    "None yet. When you decide something in a chat, the orchestrator writes it here.";
pub const FASTER_REPLIES: &str = "Faster replies";
pub const BOARD_ZOOM: &str = "Board zoom";

/// After an update: the new copy waits for the old copy to finish saving (#534).
pub const UPDATE_FINISHING: &str = "Finishing the update…";
pub const UPDATE_STUCK: &str = "Finishing the update is taking longer than usual. The old Sugento is still saving your work to the disk, and it is safe to wait. Keep waiting, or close this copy and open Sugento again in a minute. Nothing is lost either way.";
pub const UPDATE_KEEP_WAITING: &str = "Keep waiting";
pub const UPDATE_CLOSE: &str = "Close";
/// The text after "Close", and when no question can be asked.
pub const UPDATE_STILL_SAVING: &str = "The old Sugento is still saving your work, so this copy did not open. Nothing is lost. Wait a minute, then open Sugento again.";

/// Disk space shown in Settings, in decimal units.
pub fn disk_space(bytes: u64) -> String {
    match bytes {
        0 => "0 MB".to_owned(),
        1..1_000_000 => "less than 1 MB".to_owned(),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1_000_000.0),
        _ => format!("{:.1} GB", bytes as f64 / 1_000_000_000.0),
    }
}

/// Under a column's meaning on hover, once enough cards went through it.
pub fn usual_stay(time: &str) -> String {
    format!("Cards usually stay about {time} here.")
}

/// The kind of a new board column, as the "Add a column" buttons say it.
pub fn column_kind(kind: Kind) -> &'static str {
    match kind {
        Kind::Working => WORKING,
        Kind::InReview => "Being checked",
        Kind::NeedsYou => "Needs you",
        Kind::Ready => "Finished",
        Kind::Shipped => "Shipped",
    }
}

/// A repo's worker limit: "1 worker", "3 workers".
pub fn workers(count: usize) -> String {
    format!("{count} {}", if count == 1 { "worker" } else { "workers" })
}

/// Words that are only for the app and its agents. None may reach the
/// screen: the tests look for them.
#[cfg(test)]
pub const INTERNAL: [&str; 9] = [
    "lead:",
    "worker:",
    "chief",
    "needs_user",
    "steer",
    "told lead",
    "idle",
    "Queue holds",
    "folder was removed",
];

fn capital(word: &str) -> String {
    let mut letters = word.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_work_column_starts_work_and_the_prompt_names_the_repo() {
        use crate::model::Kind;
        for kind in [
            Kind::Working,
            Kind::InReview,
            Kind::Ready,
            Kind::NeedsYou,
            Kind::Shipped,
        ] {
            let (label, prompt) = super::lane_step(kind, Some("api"));
            assert!(prompt.contains("api repo"));
            assert_eq!(label.starts_with("Start"), kind == Kind::Working);
            assert_eq!(prompt.starts_with("Start"), kind == Kind::Working);
        }
    }

    #[test]
    fn internal_names_read_as_words() {
        let spec = |raw| ModelSpec::parse(raw).unwrap();
        let short = |raw| model(&spec(raw));
        assert_eq!(short("claude:sonnet"), "Sonnet 5.5");
        assert_eq!(short("claude:claude-opus-5-5"), "Opus 5.5");
        assert_eq!(short("claude:claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(short("claude:something-new"), "something-new");
        assert_eq!(short("codex"), "Codex");
        assert_eq!(short("codex:gpt-5.1"), "GPT-5.1");
        assert_eq!(short("gemini:pro"), "Gemini Pro");
        assert_eq!(full_model(&spec("claude:fable")), "Claude Fable 5.2");
        assert_eq!(full_model(&spec("gemini:flash")), "Gemini Flash");
        assert_eq!(full_model(&spec("codex")), "Codex");
        assert_eq!(agent("chief"), "Orchestrator");
        assert_eq!(agent("lead:web"), "web team lead");
        assert_eq!(agent("worker:15"), "Worker 15");
        assert_eq!(acts_next("lead:web"), "The web team lead acts next");
        assert_eq!(acts_next("the orchestrator"), "The orchestrator acts next");
        assert_eq!(speaker("lead:web"), "Team lead · web");
        assert_eq!(speaker("lead"), "Team lead");
        assert_eq!(speaker("worker:5"), "Worker 5");
    }

    #[test]
    fn a_sent_message_chip_names_who_got_it() {
        assert_eq!(sent_to("lead:api"), "sent to the api team lead");
        assert_eq!(sent_to(" lead "), "sent to the team lead");
        assert_eq!(sent_to("worker:5"), "sent to Worker 5");
        assert_eq!(sent_to("chief"), "sent to the orchestrator");
        // Saved by an older version, or by this one.
        assert_eq!(chip("told lead:api"), "Sent to the api team lead");
        assert_eq!(chip("told lead:API"), "Sent to the API team lead");
        assert_eq!(chip("sent to Worker 5"), "Sent to Worker 5");
        assert_eq!(chip("done"), "Done");
        assert_eq!(chip(""), "");
    }

    #[test]
    fn unusual_names_fall_back_to_what_was_typed() {
        let spec = |raw| model(&ModelSpec::parse(raw).unwrap());
        assert_eq!(spec("claude:claude-3-5-sonnet-20241022"), "Sonnet 3.5");
        assert_eq!(spec("claude:claude-"), "claude-");
        // No model id: the tool alone.
        assert_eq!(spec("claude:"), "Claude");
        assert_eq!(spec("gemini:2.5-pro"), "2.5-pro");
        // An agent name the glossary does not know stays as it is.
        assert_eq!(agent("reviewer:3"), "reviewer:3");
        assert_eq!(agent(""), "");
    }
}
