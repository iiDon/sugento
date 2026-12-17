//! How a lead ends a task and takes it up again. An ended card stays on the
//! board with its outcome; nothing is removed and its worker is not started
//! by the app.
//!
//! Reading an agent's request happens in `actions`; who may ask in `roles`.
//! The caller stops the worker's running turn.

use serde::{Deserialize, Serialize};

use crate::model::{AgentId, BoardColumn, Card, Kind, Project, Role, Who, now};
use crate::{card_design, question, queue};

/// The most characters a summary or a reason may have.
pub const MAX_NOTE: usize = 200;
/// How many lines of history a card keeps.
const MAX_HISTORY: usize = 30;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Cancelled,
    Failed,
}

impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Self::Success => "Success",
            Self::Cancelled => "Cancelled",
            Self::Failed => "Failed",
        }
    }
}

/// How a task ended.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub outcome: Outcome,
    /// One line that says what came of it.
    pub summary: String,
    /// The column it rests in.
    pub column: u64,
    /// Ending it cancelled its queued issue; reopening takes that back. Kept
    /// apart from the card's `reopen_issue`, which belongs to closing it.
    #[serde(default)]
    pub cancelled_issue: bool,
}

/// One thing that happened to a card.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Unix seconds.
    pub at: u64,
    pub text: String,
}

/// Where a lead put a card that has not ended.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub column: u64,
    /// The kind the card's state had then. It stays there while its state is
    /// of this kind or of the column's own.
    pub over: Kind,
}

/// What the card tools keep on a card.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Marks {
    pub ended: Option<Ended>,
    pub placed: Option<Placed>,
    pub history: Vec<Entry>,
    /// The user put it away: off the board, still found in the archive.
    pub archived: bool,
    /// Why the worker's folder was kept after the task ended ("kept: 2
    /// unpushed commits"); empty when it was removed or not looked at.
    pub folder: String,
    /// Which `spawn` call started the card, so a replay after a restart finds it.
    pub spawn: Option<u64>,
}

/// Data saved by an earlier version marked the cancel of an ended card on the
/// card itself; it belongs to the ending. A card that has ended is never
/// closed, so the card's mark cannot be one from closing it.
pub fn upgrade(project: &mut Project) {
    for card in &mut project.cards {
        if let Some(ended) = &mut card.marks.ended {
            ended.cancelled_issue |= std::mem::take(&mut card.reopen_issue);
        }
    }
}

/// A task that said `done` and has no pull request is finished: it ends as a
/// success and leaves the board for the archive. Returns how many.
pub fn retire_done(project: &mut Project, now_secs: u64) -> usize {
    let Some(column) = done_column(project, None).ok().map(|c| c.id) else {
        return 0;
    };
    let ids: Vec<u64> = project
        .cards
        .iter()
        .filter(|c| {
            c.pr.is_none()
                && !c.merged
                && !c.closed
                && c.marks.ended.is_none()
                && matches!(
                    crate::status::of_card(project, c),
                    crate::status::State::Done { ready: false }
                )
        })
        .map(|c| c.id)
        .collect();
    for id in &ids {
        if let Some(card) = project.cards.iter_mut().find(|c| c.id == *id) {
            card.needs_user = false;
            card.updated = now_secs;
            card.marks.placed = None;
            card.marks.archived = true;
            card.marks.ended = Some(Ended {
                outcome: Outcome::Success,
                summary: "Done, no pull request".to_owned(),
                column,
                cancelled_issue: false,
            });
            record(
                card,
                "done without a pull request: left the board".to_owned(),
            );
        }
    }
    ids.len()
}

/// The card the sender may change.
pub(crate) fn target(project: &Project, from: AgentId, id: u64) -> Result<&Card, String> {
    let sender = project.agent(from).ok_or("Unknown agent.")?;
    let card = project
        .cards
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| format!("There is no card {id}."))?;
    if let Role::Lead { repo } = sender.role
        && card.repo != repo
    {
        return Err(format!("Card {id} belongs to another repo."));
    }
    if card.closed {
        return Err(format!("Card {id} is closed: its folder was removed."));
    }
    if card.merged {
        return Err(format!("Card {id} is merged; start a new worker instead."));
    }
    Ok(card)
}

/// One plain line, not empty and not too long.
fn note(what: &str, text: &str) -> Result<String, String> {
    let text = card_design::clean(text);
    if text.is_empty() {
        return Err(format!("Say a one line {what}."));
    }
    if text.chars().count() > MAX_NOTE {
        return Err(format!(
            "The {what} is too long: at most {MAX_NOTE} characters."
        ));
    }
    Ok(text)
}

/// The done column with this name, or the first one.
fn done_column<'a>(project: &'a Project, name: Option<&str>) -> Result<&'a BoardColumn, String> {
    let done = || project.columns.iter().filter(|c| c.kind == Kind::Shipped);
    let found = match name.map(str::trim) {
        None | Some("") => done().next(),
        Some(name) => done().find(|c| c.name.eq_ignore_ascii_case(name)),
    };
    found.ok_or_else(|| {
        let known: Vec<&str> = done().map(|c| c.name.as_str()).collect();
        format!(
            "An ended card rests in a done column. Done columns: {}.",
            known.join(", ")
        )
    })
}

/// The column with this name.
fn named<'a>(project: &'a Project, name: &str) -> Result<&'a BoardColumn, String> {
    let name = name.trim();
    let columns = &project.columns;
    columns
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            let known: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
            format!(
                "There is no column `{name}`. Columns: {}.",
                known.join(", ")
            )
        })
}

/// Puts a card in another column. The app still moves it when its state
/// changes to another kind.
pub fn move_card(
    project: &mut Project,
    from: AgentId,
    id: u64,
    column: &str,
    reason: Option<&str>,
) -> Result<(), String> {
    let card = target(project, from, id)?;
    if card.marks.ended.is_some() {
        return Err(format!("Card {id} has ended; use `reopen_card`."));
    }
    if card.kind == Kind::NeedsYou {
        return Err(format!(
            "Card {id} needs attention, so it stays where the user sees it."
        ));
    }
    let over = card.kind;
    let column = named(project, column)?;
    match column.kind {
        Kind::Shipped => return Err("To end a task use `finish_card`.".to_owned()),
        Kind::NeedsYou => {
            return Err(format!(
                "`{}` is for what needs the user; ask with `ask_user`.",
                column.name
            ));
        }
        _ => {}
    }
    let (column, name) = (column.id, column.name.clone());
    let why = match reason.map(card_design::clean) {
        Some(why) if !why.is_empty() => format!(": {}", note("reason", &why)?),
        _ => String::new(),
    };
    let by = project
        .agent(from)
        .map_or("", |a| a.name.as_str())
        .to_owned();
    if let Some(card) = project.cards.iter_mut().find(|c| c.id == id) {
        card.marks.placed = Some(Placed { column, over });
        card.updated = now();
        record(card, format!("moved to {name} by {by}{why}"));
    }
    Ok(())
}

/// The user puts a finished card away, or brings it back. Nothing is removed
/// and agents cannot ask for it.
pub fn archive(project: &mut Project, id: u64, away: bool) {
    let card = project.cards.iter_mut().find(|c| c.id == id);
    if let Some(card) = card.filter(|c| c.is_over() && c.marks.archived != away) {
        card.marks.archived = away;
        let what = if away { "archived" } else { "unarchived" };
        record(card, format!("{what} by you"));
    }
}

pub(crate) fn record(card: &mut Card, text: String) {
    let history = &mut card.marks.history;
    history.push(Entry { at: now(), text });
    let extra = history.len().saturating_sub(MAX_HISTORY);
    history.drain(..extra);
}

/// Ends a card's task. Returns its worker, whose turn must be stopped.
pub fn finish(
    project: &mut Project,
    from: AgentId,
    id: u64,
    outcome: Outcome,
    column: Option<&str>,
    summary: &str,
) -> Result<AgentId, String> {
    let card = target(project, from, id)?;
    if card.marks.ended.is_some() {
        return Err(format!(
            "Card {id} has already ended; use `reopen_card` first."
        ));
    }
    let worker = card.worker;
    let summary = note("summary", summary)?;
    let column = done_column(project, column)?;
    let (column, name) = (column.id, column.name.clone());
    let by = project
        .agent(from)
        .map_or("", |a| a.name.as_str())
        .to_owned();
    // The app must not start a cancelled issue again. Whether this cancelled
    // it is kept, so that reopening can take that back.
    let ours = outcome == Outcome::Cancelled && queue::cancel(project, id);
    if let Some(card) = project.cards.iter_mut().find(|c| c.id == id) {
        card.needs_user = false;
        card.updated = now();
        let word = outcome.word().to_lowercase();
        record(
            card,
            format!("ended as {word} in {name} by {by}: {summary}"),
        );
        card.marks.placed = None;
        card.marks.ended = Some(Ended {
            outcome,
            summary,
            column,
            cancelled_issue: ours,
        });
    }
    if let Some(agent) = project.agent_mut(worker) {
        // Nothing that waits for it may start it again.
        agent.inbox.clear();
        agent.notes.clear();
        agent.outbox.clear();
        agent.unsent = None;
        agent.busy = false;
        agent.in_flight = false;
        agent.activity.clear();
        agent.error.clear();
        agent.kept.clear();
        question::cancel(agent);
        agent.needs_user = false;
        let word = outcome.word().to_lowercase();
        agent.push(Who::System, format!("{by} ended this task as {word}."));
    }
    Ok(worker)
}

/// Takes an ended task up again and tells its worker why.
pub fn reopen(
    project: &mut Project,
    from: AgentId,
    id: u64,
    column: Option<&str>,
    reason: &str,
) -> Result<(), String> {
    let card = target(project, from, id)?;
    if card.marks.ended.is_none() {
        return Err(format!("Card {id} has not ended."));
    }
    let worker = project
        .agent(card.worker)
        .ok_or_else(|| format!("The worker of card {id} is gone; start a new one."))?;
    // The user's Stop wins.
    if worker.stopped_by_user {
        return Err(format!(
            "The user stopped the worker of card {id}; only the user can start it again."
        ));
    }
    let worker = worker.id;
    let reason = note("reason", reason)?;
    if queue::taken_over(project, id) {
        return Err(format!("The task of card {id} has a newer attempt."));
    }
    // Checked before anything changes: a new turn counts as Working.
    let column = match column {
        Some(name) => {
            let found = named(project, name)?;
            if !matches!(found.kind, Kind::Working | Kind::InReview | Kind::Ready) {
                return Err(format!("An open task cannot go to `{}`.", found.name));
            }
            Some(found.id)
        }
        None => None,
    };
    let by = project
        .agent(from)
        .map_or("", |a| a.name.as_str())
        .to_owned();
    queue::reopen(project, id);
    queue::uncancel(project, id);
    if let Some(card) = project.cards.iter_mut().find(|c| c.id == id) {
        card.marks.ended = None;
        card.marks.folder.clear();
        card.marks.archived = false;
        card.marks.placed = column.map(|column| Placed {
            column,
            over: Kind::Working,
        });
        card.done = false;
        card.finished = Some(false);
        card.updated = now();
        record(card, format!("reopened by {by}: {reason}"));
    }
    project.deliver(worker, &by, &format!("Your task is open again: {reason}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The demo project with its first worker's card and that repo's lead.
    fn team() -> (Project, u64, AgentId, AgentId) {
        let mut project = crate::demo::state().projects.remove(0);
        let card = &mut project.cards[0];
        (card.done, card.merged, card.closed) = (false, false, false);
        let (id, worker, repo) = (card.id, card.worker, card.repo);
        let lead = project.lead_of(repo).unwrap().id;
        (project, id, worker, lead)
    }

    fn card(project: &Project, id: u64) -> &Card {
        project.cards.iter().find(|c| c.id == id).unwrap()
    }

    #[test]
    fn a_finished_card_stays_with_its_outcome() {
        for outcome in [Outcome::Success, Outcome::Cancelled, Outcome::Failed] {
            let (mut p, id, worker, lead) = team();
            p.deliver(worker, "system", "fix it");
            let cards = p.cards.len();
            assert_eq!(
                finish(&mut p, lead, id, outcome, None, " all\n good "),
                Ok(worker)
            );
            p.refresh_cards();
            assert_eq!(p.cards.len(), cards);
            let card = card(&p, id);
            assert!(card.is_finished());
            assert_eq!(card.kind, Kind::Shipped);
            assert_eq!(card.label, "all good");
            assert_eq!(card.marks.history.len(), 1);
            let done = p.column_of(Kind::Shipped).unwrap();
            assert_eq!(card.marks.ended.as_ref().unwrap().column, done.id);
            // The hidden done column shows while a card rests in it.
            assert!(!done.shown && p.shows(done));
            assert!(p.agent(worker).unwrap().inbox.is_empty());
        }
    }

    #[test]
    fn only_a_done_column_takes_an_ended_card() {
        let (mut p, id, _, lead) = team();
        let why = finish(&mut p, lead, id, Outcome::Success, Some("Building"), "x").unwrap_err();
        assert!(why.contains("done column"), "{why}");
        let name = p.column_title(Kind::Shipped).to_uppercase();
        assert!(finish(&mut p, lead, id, Outcome::Success, Some(&name), "x").is_ok());
    }

    #[test]
    fn who_and_what_is_refused() {
        let (mut p, id, _, lead) = team();
        let other = p
            .agents
            .iter()
            .find(|a| matches!(a.role, Role::Lead { repo } if repo != card(&p, id).repo))
            .unwrap()
            .id;
        let ok = Outcome::Success;
        assert!(finish(&mut p, other, id, ok, None, "x").is_err());
        assert!(finish(&mut p, lead, 9999, ok, None, "x").is_err());
        assert!(finish(&mut p, lead, id, ok, None, "  ").is_err());
        assert!(finish(&mut p, lead, id, ok, None, &"x".repeat(MAX_NOTE + 1)).is_err());
        assert!(reopen(&mut p, lead, id, None, "x").is_err());
        assert!(card(&p, id).marks.ended.is_none());
        let chief = p.chief().unwrap().id;
        assert!(finish(&mut p, chief, id, ok, None, "x").is_ok());
        assert!(finish(&mut p, lead, id, ok, None, "x").is_err());
    }

    #[test]
    fn reopening_tells_the_worker_why() {
        let (mut p, id, worker, lead) = team();
        finish(&mut p, lead, id, Outcome::Failed, None, "x").unwrap();
        reopen(&mut p, lead, id, None, "try the other way").unwrap();
        let card = card(&p, id);
        assert!(!card.is_finished() && card.marks.ended.is_none());
        let inbox = &p.agent(worker).unwrap().inbox;
        assert!(inbox.back().unwrap().ends_with("try the other way"));
    }

    #[test]
    fn a_user_stop_wins_over_reopening() {
        let (mut p, id, worker, lead) = team();
        finish(&mut p, lead, id, Outcome::Cancelled, None, "x").unwrap();
        p.agent_mut(worker).unwrap().stopped_by_user = true;
        let why = reopen(&mut p, lead, id, None, "again").unwrap_err();
        assert!(why.contains("only the user"), "{why}");
        assert!(card(&p, id).marks.ended.is_some());
        assert!(p.agent(worker).unwrap().inbox.is_empty());
    }

    #[test]
    fn a_card_saved_without_marks_loads_empty() {
        let (p, id, _, _) = team();
        let mut saved = serde_json::to_value(card(&p, id)).unwrap();
        assert!(saved.as_object_mut().unwrap().remove("marks").is_some());
        let loaded: Card = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded.marks, Marks::default());
    }

    #[test]
    fn reopening_a_cancelled_card_takes_the_cancel_back() {
        let (mut p, id, _, lead) = team();
        let (repo, issue) = (card(&p, id).repo, card(&p, id).issue.unwrap());
        p.queue.clear();
        let cancelled = |p: &Project| p.queue.iter().any(|i| i.issue == issue && i.cancelled);
        finish(&mut p, lead, id, Outcome::Cancelled, None, "x").unwrap();
        assert!(cancelled(&p));
        reopen(&mut p, lead, id, None, "needed after all").unwrap();
        assert!(!cancelled(&p));
        let item = p.queue.iter().find(|i| i.issue == issue).unwrap();
        assert_eq!((item.repo, item.card), (repo, Some(id)));
    }

    #[test]
    fn only_a_finished_card_is_archived_and_reopening_brings_it_back() {
        let (mut p, id, _, lead) = team();
        archive(&mut p, id, true);
        assert!(!card(&p, id).is_archived());
        finish(&mut p, lead, id, Outcome::Success, None, "x").unwrap();
        archive(&mut p, id, true);
        assert!(card(&p, id).is_archived());
        let history = &card(&p, id).marks.history;
        assert_eq!(history.last().unwrap().text, "archived by you");
        reopen(&mut p, lead, id, None, "again").unwrap();
        assert!(!card(&p, id).marks.archived);
    }

    #[test]
    fn the_apps_own_moves_are_in_the_history() {
        let (mut p, id, worker, _) = team();
        p.agent_mut(worker).unwrap().busy = true;
        p.refresh_cards();
        let lines = card(&p, id).marks.history.len();
        p.cards.iter_mut().find(|c| c.id == id).unwrap().merged = true;
        p.refresh_cards();
        p.refresh_cards();
        let history = &card(&p, id).marks.history;
        assert_eq!(history.len(), lines + 1);
        let name = p.column_title(Kind::Shipped);
        assert_eq!(history[lines].text, format!("moved to {name} by the app"));
    }

    #[test]
    fn a_missing_folder_does_not_close_a_cancelled_card_or_lose_its_cancel() {
        let (mut p, id, worker, lead) = team();
        p.queue.clear();
        let folder = std::path::PathBuf::from("gone");
        let opened = p.cards.iter_mut().find(|c| c.id == id).unwrap();
        (opened.worktree, opened.finished, opened.pr) = (folder.clone(), Some(false), None);
        let issue = opened.issue.unwrap();
        p.agent_mut(worker).unwrap().ready = true;
        // Two looks that miss the folder, far enough apart to close a card.
        let look = |p: &mut Project| {
            let seen = [(folder.clone(), crate::status::Seen::Missing)].into();
            let mut missing = Default::default();
            crate::status::check_folders(p, &seen, &mut missing, 1000);
            crate::status::check_folders(p, &seen, &mut missing, 5000);
        };
        let mut open = p.clone();
        look(&mut open);
        assert!(card(&open, id).closed, "an open card does close");
        finish(&mut p, lead, id, Outcome::Cancelled, None, "x").unwrap();
        look(&mut p);
        assert!(!card(&p, id).closed);
        reopen(&mut p, lead, id, None, "needed after all").unwrap();
        assert!(!p.queue.iter().any(|i| i.issue == issue && i.cancelled));
    }

    #[test]
    fn a_missing_folder_never_sets_needs_user() {
        let (mut p, id, worker, _) = team();
        let folder = std::path::PathBuf::from("gone");
        let opened = p.cards.iter_mut().find(|c| c.id == id).unwrap();
        (opened.worktree, opened.finished, opened.pr) = (folder.clone(), Some(false), None);
        opened.needs_user = true;
        p.agent_mut(worker).unwrap().ready = true;
        let seen = [(folder, crate::status::Seen::Missing)].into();
        let mut missing = Default::default();
        crate::status::check_folders(&mut p, &seen, &mut missing, 1000);
        crate::status::check_folders(&mut p, &seen, &mut missing, 5000);
        p.refresh_cards();
        let card = card(&p, id);
        assert!(card.closed && !card.needs_user);
        assert_ne!(card.kind, Kind::NeedsYou);
    }

    #[test]
    fn a_lead_cancels_only_its_own_workers_and_the_chief_any() {
        let (mut p, id, worker, lead) = team();
        let other = p
            .agents
            .iter()
            .find(|a| matches!(a.role, Role::Lead { repo } if repo != card(&p, id).repo))
            .unwrap()
            .id;
        let why = finish(&mut p, other, id, Outcome::Cancelled, None, "x").unwrap_err();
        assert!(why.contains("another repo"), "{why}");
        assert!(card(&p, id).marks.ended.is_none());
        // The own lead cancels; the worker's turn is cleared and stays idle.
        p.agent_mut(worker).unwrap().busy = true;
        assert_eq!(
            finish(&mut p, lead, id, Outcome::Cancelled, None, "x"),
            Ok(worker)
        );
        let agent = p.agent(worker).unwrap();
        assert!(!agent.busy && agent.inbox.is_empty());
        // A user stop wins: the cancelled worker cannot be reopened.
        p.agent_mut(worker).unwrap().stopped_by_user = true;
        let why = reopen(&mut p, lead, id, None, "again").unwrap_err();
        assert!(why.contains("only the user"), "{why}");
        let chief = p.chief().unwrap().id;
        let (mut q, id, _, _) = team();
        assert!(finish(&mut q, chief, id, Outcome::Cancelled, None, "x").is_ok());
    }

    #[test]
    fn a_newer_attempt_blocks_reopening() {
        let (mut p, id, _, lead) = team();
        finish(&mut p, lead, id, Outcome::Cancelled, None, "x").unwrap();
        let mut newer = card(&p, id).clone();
        newer.id = 9999;
        newer.marks = Marks::default();
        p.cards.push(newer);
        let why = reopen(&mut p, lead, id, None, "again").unwrap_err();
        assert!(why.contains("newer attempt"), "{why}");
    }

    /// A second review column, as column tools will make.
    fn add_testing(p: &mut Project) -> u64 {
        let id = 99;
        p.columns.push(BoardColumn {
            id,
            name: "Testing".to_owned(),
            meaning: String::new(),
            kind: Kind::InReview,
            shown: true,
            folded: None,
            by_user: false,
        });
        id
    }

    #[test]
    fn a_move_wins_until_the_state_changes_kind() {
        let (mut p, id, worker, lead) = team();
        let testing = add_testing(&mut p);
        // Working on the code: a running worker's card follows its stage.
        let agent = p.agent_mut(worker).unwrap();
        agent.busy = true;
        agent.activity = "Editing a.rs".to_owned();
        agent.stage = crate::stage::Stage::Code;
        p.refresh_cards();
        assert_eq!(card(&p, id).kind, Kind::Working);
        move_card(&mut p, lead, id, "testing", Some("tests started")).unwrap();
        p.agent_mut(worker).unwrap().activity = "Thinking".to_owned();
        p.refresh_cards();
        assert_eq!(p.column_for(card(&p, id)).unwrap().id, testing);
        assert_eq!(card(&p, id).kind, Kind::Working);
        let history = &card(&p, id).marks.history;
        assert!(history.last().unwrap().text.ends_with("tests started"));
        assert!(
            history
                .last()
                .unwrap()
                .text
                .starts_with("moved to Testing by ")
        );
        // A question to the user beats the lead's choice.
        let c = p.cards.iter_mut().find(|c| c.id == id).unwrap();
        c.marks.placed = Some(Placed {
            column: testing,
            over: Kind::Ready,
        });
        p.refresh_cards();
        assert_eq!(card(&p, id).marks.placed, None);
        assert_eq!(p.column_for(card(&p, id)).unwrap().kind, Kind::Working);
    }

    #[test]
    fn a_done_card_without_a_pull_request_leaves_the_board() {
        let (mut p, id, worker, _) = team();
        let agent = p.agent_mut(worker).unwrap();
        agent.busy = false;
        agent.inbox.clear();
        agent.error.clear();
        agent.kept.clear();
        agent.ready = true;
        let c = p.cards.iter_mut().find(|c| c.id == id).unwrap();
        (c.pr, c.done, c.updated) = (None, true, now() - 3600);
        assert!(retire_done(&mut p, now()) >= 1);
        p.refresh_cards();
        let c = card(&p, id);
        assert!(c.is_archived(), "it is put away");
        assert_eq!(c.marks.ended.as_ref().unwrap().outcome, Outcome::Success);
        // Not done yet, or with a pull request: it stays.
        let (mut p, id, ..) = team();
        let c = p.cards.iter_mut().find(|c| c.id == id).unwrap();
        (c.pr, c.done) = (None, false);
        retire_done(&mut p, now());
        p.refresh_cards();
        assert!(!card(&p, id).is_archived());
    }

    #[test]
    fn a_merged_card_is_never_your_call() {
        let (mut p, id, worker, _) = team();
        let c = p.cards.iter_mut().find(|c| c.id == id).unwrap();
        let mut pr = c.pr.clone().unwrap_or(crate::model::PrInfo {
            number: 1,
            branch: "b".into(),
            state: String::new(),
            review: String::new(),
            mergeable: String::new(),
            checks_total: 0,
            checks_passed: 0,
            checks_failed: 0,
        });
        pr.state = "MERGED".into();
        c.pr = Some(pr);
        // A failed turn would ask for the user.
        p.agent_mut(worker).unwrap().error = "boom".into();
        p.refresh_cards();
        assert_eq!(card(&p, id).kind, Kind::Shipped);
    }

    #[test]
    fn moves_that_hide_a_card_are_refused() {
        let (mut p, id, _, lead) = team();
        p.cards[0].kind = Kind::Working;
        for column in ["Shipped", "Your call", "Nowhere"] {
            assert!(
                move_card(&mut p, lead, id, column, None).is_err(),
                "{column}"
            );
        }
        p.cards[0].kind = Kind::NeedsYou;
        assert!(move_card(&mut p, lead, id, "Checking", None).is_err());
        finish(&mut p, lead, id, Outcome::Success, None, "x").unwrap();
        assert!(move_card(&mut p, lead, id, "Checking", None).is_err());
        assert!(reopen(&mut p, lead, id, Some("Shipped"), "x").is_err());
        assert!(card(&p, id).marks.ended.is_some());
        reopen(&mut p, lead, id, Some("Checking"), "x").unwrap();
        assert!(card(&p, id).marks.placed.is_some());
    }
}
