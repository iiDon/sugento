//! The task queue: a lead plans its tasks once, and the app starts each one
//! when it may. Tasks are known by their GitHub issue number, per repo.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::events::{self, Event};
use crate::model::{Card, Kind, Project, Role};

/// One planned task.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Item {
    pub repo: usize,
    pub issue: u64,
    pub title: String,
    pub task: String,
    pub branch: Option<String>,
    pub model: Option<String>,
    /// Files or folders the task changes.
    pub files: Vec<String>,
    /// Issues that must be merged first.
    pub after: Vec<u64>,
    /// The card of the worker that was started for it. This is the id of the
    /// active attempt: every start makes a new card, and ids are never reused.
    pub card: Option<u64>,
    /// Attempts that failed. At `MAX_FAILURES` the breaker is open.
    pub failed: u32,
    /// Why the last attempt failed, in plain words. Empty when none failed.
    pub last_failure: String,
    pub merged: bool,
    /// The user cancelled it; it is never started.
    pub cancelled: bool,
    /// Why it is blocked, as the lead was last told.
    pub told: String,
    /// Why it was not started at its last try, such as a base behind main.
    /// It is tried again after `RECHECK`; this never uses up an attempt.
    pub held: String,
    /// When it was held, in Unix seconds.
    pub held_at: u64,
}

impl Item {
    pub fn waiting(&self) -> bool {
        self.card.is_none() && !self.merged && !self.cancelled
    }

    /// Held back at `now`: not tried again yet.
    fn held_at(&self, now: u64) -> bool {
        !self.held.is_empty() && self.held_at <= now && now < self.held_at.saturating_add(RECHECK)
    }

    /// It failed too often, so nothing but the user may try it again.
    pub fn broken(&self) -> bool {
        self.failed >= MAX_FAILURES && !self.merged && !self.cancelled
    }

    /// What the board shows for an open breaker: the count and the last reason.
    pub fn broken_line(&self) -> String {
        format!("Failed {} times.{}", self.failed, self.reason())
    }

    fn reason(&self) -> String {
        match self.last_failure.trim() {
            "" => String::new(),
            why if why.ends_with(['.', '!', '?']) => format!(" Last reason: {why}"),
            why => format!(" Last reason: {why}."),
        }
    }
}

/// How many failed attempts open the breaker.
pub const MAX_FAILURES: u32 = 3;

/// How long a held task waits before it is tried again, in seconds.
pub const RECHECK: u64 = 120;

/// Why an attempt failed when the app closed during its turn.
pub const RESTART: &str = "its turn was cut when the app closed";

/// How long a silent worker is left alone, as a poll that started before it
/// opened a pull request may still be on its way.
const SETTLE: u64 = 60;

/// What follows a failed attempt.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// The task is ready again; the old card has to go.
    Retry { tries: u32 },
    /// The breaker opened; the card stays and waits for the user.
    Broken,
}

/// Counts the attempt on this card as failed, for the reason `why`. None when
/// it is not the active attempt of an open queued task, or the user stopped
/// its worker.
pub fn attempt_failed(project: &mut Project, card_id: u64, why: &str) -> Option<Failure> {
    let card = project.cards.iter().find(|c| c.id == card_id)?;
    let stopped = project
        .agent(card.worker)
        .is_some_and(|a| a.stopped_by_user);
    // With a pull request, "done" or a report there is work to keep.
    if stopped || card.is_finished() || card.merged || card.pr.is_some() {
        return None;
    }
    let item = project.queue.iter_mut().find(|item| {
        item.card == Some(card_id) && !item.task.is_empty() && !item.broken() && !item.cancelled
    })?;
    item.failed += 1;
    item.last_failure = why.trim().to_owned();
    if item.broken() {
        return Some(Failure::Broken);
    }
    item.card = None;
    Some(Failure::Retry { tries: item.failed })
}

/// Counts a turn cut by the app closing as a failed attempt, so a turn that
/// takes the app down cannot loop. The worker and its card stay. True when
/// this opened the breaker.
pub fn count_restart(project: &mut Project, card_id: u64) -> bool {
    // With a pull request there is work to keep, as in `attempt_failed`.
    let open = |c: &Card| c.id == card_id && c.pr.is_none();
    if !project.cards.iter().any(open) {
        return false;
    }
    let item = project.queue.iter_mut().find(|item| {
        item.card == Some(card_id) && !item.task.is_empty() && !item.broken() && !item.cancelled
    });
    item.is_some_and(|item| {
        item.failed += 1;
        item.last_failure = RESTART.to_owned();
        item.broken()
    })
}

/// The cards whose worker ended its last turn without a word: no action, no
/// pull request, no question.
pub fn silent_exits(project: &Project, repo: usize, now: u64) -> Vec<u64> {
    project
        .cards
        .iter()
        .filter(|card| {
            card.repo == repo
                && crate::status::stalled(project, card)
                && project.agent(card.worker).is_some_and(|a| {
                    now >= card.updated.max(a.turn_ended) + SETTLE
                        && a.silent
                        && a.ready
                        && !a.busy
                        && a.inbox.is_empty()
                        && a.error.is_empty()
                        && !a.needs_user
                        && crate::resume::may_start(a)
                })
        })
        .map(|card| card.id)
        .collect()
}

/// The refusal for an issue whose breaker is open.
pub fn broken_note(project: &Project, repo: usize, issue: u64) -> Option<String> {
    let item = project
        .queue
        .iter()
        .find(|item| item.repo == repo && item.issue == issue && item.broken())?;
    let last = match item.last_failure.as_str() {
        "" => String::new(),
        why => format!(" (last: {why})"),
    };
    Some(format!(
        "Issue #{issue} failed {MAX_FAILURES} times{last}, so nothing new was started. Only the user can try it again."
    ))
}

/// Use the same saved reason for ordinary failures and interrupted turns.
pub fn report_breaker(project: &mut Project, card_id: u64) {
    let Some(item) = project
        .queue
        .iter()
        .find(|i| i.card == Some(card_id) && i.broken())
    else {
        return;
    };
    let Some(card) = project.cards.iter().find(|c| c.id == card_id) else {
        return;
    };
    let worker = card.worker;
    let lead = project.lead_of(item.repo).map(|a| a.id);
    let issue = item.issue;
    let failure = format!("failed {} times.{}", item.failed, item.reason());
    if let Some(agent) = project.agent_mut(worker) {
        agent.error = format!("This task {failure} Press Retry to try again.");
    }
    if let Some(lead) = lead {
        let text = format!(
            "Issue #{issue} {failure} Wait for the user to retry it. Do not start it another way."
        );
        project.deliver(lead, "system", &text);
    }
}

/// Is the breaker open for the task on this card?
pub fn broken_card(project: &Project, card_id: u64) -> bool {
    project
        .queue
        .iter()
        .any(|item| item.card == Some(card_id) && item.broken())
}

/// The user acted on this card (Retry, a message, or removing it), which
/// closes its breaker. Nothing is started by this.
pub fn reopen(project: &mut Project, card_id: u64) {
    for item in &mut project.queue {
        if item.card == Some(card_id) && item.broken() {
            item.failed = 0;
            item.last_failure.clear();
        }
    }
}

/// Is there another card that works, or worked, on this card's issue and was
/// not dropped?
pub fn taken_over(project: &Project, card_id: u64) -> bool {
    let Some(card) = project.cards.iter().find(|c| c.id == card_id) else {
        return false;
    };
    card.issue.is_some()
        && project.cards.iter().any(|other| {
            other.id != card_id
                && other.repo == card.repo
                && other.issue == card.issue
                && live(project, other)
        })
}

/// Takes back the cancel that ending this card made.
pub fn uncancel(project: &mut Project, card_id: u64) {
    let Some(card) = project.cards.iter_mut().find(|c| c.id == card_id) else {
        return;
    };
    let (repo, issue) = (card.repo, card.issue);
    let ended = card.marks.ended.as_mut();
    if !ended.is_some_and(|ended| std::mem::take(&mut ended.cancelled_issue)) {
        return;
    }
    for item in &mut project.queue {
        if item.repo == repo && Some(item.issue) == issue {
            item.cancelled = false;
            item.card = Some(card_id);
        }
    }
}

/// Is this card an old attempt? Its reports and results no longer count.
pub fn stale(project: &Project, card_id: u64) -> bool {
    let Some(card) = project.cards.iter().find(|c| c.id == card_id) else {
        return false;
    };
    project.queue.iter().any(|item| {
        item.repo == card.repo
            && Some(item.issue) == card.issue
            && item.card != Some(card_id)
            && (item.card.is_some() || item.failed > 0)
    })
}

/// A task a worker has now: it is not merged yet.
pub struct Running {
    pub repo: usize,
    pub issue: Option<u64>,
    pub files: Vec<String>,
}

/// How many more workers may start: in total, and per repo.
pub struct Slots {
    pub total: usize,
    pub repo: Vec<usize>,
}

/// Do two file lists share a file? A folder covers everything in it.
fn clash(a: &[String], b: &[String]) -> bool {
    let plain = |path: &String| {
        let path = path.trim().replace('\\', "/").to_lowercase();
        path.trim_start_matches("./")
            .trim_end_matches('/')
            .to_owned()
    };
    let inside = |file: &str, folder: &str| {
        file.strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    a.iter().map(plain).any(|x| {
        b.iter()
            .map(plain)
            .any(|y| x == y || inside(&x, &y) || inside(&y, &x))
    })
}

/// The waiting items that may start now, in queue order. An item that has to
/// wait does not hold back the ones after it.
pub fn next_to_start(
    queue: &[Item],
    running: &[Running],
    merged: &[(usize, u64)],
    free: &Slots,
) -> Vec<Item> {
    let mut start: Vec<Item> = Vec::new();
    let mut total = free.total;
    let mut per_repo = free.repo.clone();
    for item in queue.iter().filter(|item| item.waiting()) {
        let Some(slot) = per_repo.get_mut(item.repo) else {
            continue;
        };
        if total == 0 || *slot == 0 {
            continue;
        }
        let done = |issue: u64| merged.contains(&(item.repo, issue));
        if done(item.issue) || !item.after.iter().all(|issue| done(*issue)) {
            continue;
        }
        // The same issue, or the same files, as a running or just picked task.
        let taken = running
            .iter()
            .filter(|task| task.repo == item.repo)
            .any(|task| task.issue == Some(item.issue) || clash(&task.files, &item.files))
            || start
                .iter()
                .filter(|other| other.repo == item.repo)
                .any(|other| other.issue == item.issue || clash(&other.files, &item.files));
        if taken {
            continue;
        }
        total -= 1;
        *slot -= 1;
        start.push(item.clone());
    }
    start
}

/// `next_to_start` for a project as it is now.
pub fn ready(project: &Project) -> Vec<Item> {
    ready_at(project, crate::model::now())
}

/// `ready` at the time `now`: a held task waits out its `RECHECK`.
fn ready_at(project: &Project, now: u64) -> Vec<Item> {
    let running: Vec<Running> = project
        .cards
        .iter()
        .filter(|card| live(project, card))
        .map(|card| Running {
            repo: card.repo,
            issue: card.issue,
            files: project
                .queue
                .iter()
                .find(|item| item.card == Some(card.id))
                .map(|item| item.files.clone())
                .unwrap_or_default(),
        })
        .collect();
    let queue: Vec<Item> = project
        .queue
        .iter()
        .filter(|item| !item.held_at(now))
        .cloned()
        .collect();
    next_to_start(&queue, &running, &merged_issues(project), &slots(project))
}

fn merged_issues(project: &Project) -> Vec<(usize, u64)> {
    project
        .queue
        .iter()
        .filter(|item| item.merged)
        .map(|item| (item.repo, item.issue))
        .chain(
            project
                .cards
                .iter()
                .filter(|card| card.merged && !card.closed)
                .filter_map(|card| Some((card.repo, card.issue?))),
        )
        .collect()
}

/// A worker holds a slot while it works, has mail, or its folder is being
/// made. One that only waits for a review does not.
fn slots(project: &Project) -> Slots {
    let busy: Vec<usize> = project
        .agents
        .iter()
        .filter_map(|agent| {
            let Role::Worker { repo, card } = agent.role else {
                return None;
            };
            if project.archived(agent) || project.rests(agent) {
                return None;
            }
            let failed = project
                .cards
                .iter()
                .any(|c| c.id == card && setup_failed(project, c));
            // Mail waiting for a stopped worker runs nothing, so it holds no slot.
            let mail = !agent.inbox.is_empty() && !agent.stopped_by_user;
            let holds = agent.busy || !agent.ready || mail;
            // Nor does one that gave up on a usage limit and waits for the user.
            // A pause that ends by itself keeps its slot.
            let gave_up = agent.needs_user && agent.resume.paused_until > crate::model::now();
            (holds && !failed && !gave_up).then_some(repo)
        })
        .collect();
    Slots {
        total: project.max_running.saturating_sub(busy.len()),
        repo: project
            .repos
            .iter()
            .enumerate()
            .map(|(index, repo)| match repo.max_workers {
                0 => usize::MAX,
                limit => limit.saturating_sub(busy.iter().filter(|r| **r == index).count()),
            })
            .collect(),
    }
}

/// The worker's worktree could not be made, so it never starts.
fn setup_failed(project: &Project, card: &Card) -> bool {
    project
        .agent(card.worker)
        .is_some_and(|a| !a.ready && !a.error.is_empty())
}

/// A card whose task is still going on.
fn live(project: &Project, card: &Card) -> bool {
    // A cancelled or failed task may be given to a new worker.
    let dropped = card
        .marks
        .ended
        .as_ref()
        .is_some_and(|e| e.outcome != crate::card_tools::Outcome::Success);
    !card.merged && !dropped && !setup_failed(project, card)
}

/// The card of the unmerged task for this issue, if there is one.
pub fn live_card(project: &Project, repo: usize, issue: u64) -> Option<&Card> {
    project
        .cards
        .iter()
        .find(|c| c.repo == repo && c.issue == Some(issue) && live(project, c))
}

/// The card of the unmerged task that the spawn with this print started.
pub fn live_spawn(project: &Project, repo: usize, print: u64) -> Option<&Card> {
    project
        .cards
        .iter()
        .find(|c| c.repo == repo && c.marks.spawn == Some(print) && live(project, c))
}

/// The refusal for an issue a worker already has.
pub fn taken_note(project: &Project, card: &Card) -> String {
    let worker = project
        .agent(card.worker)
        .map(|a| a.name.as_str())
        .unwrap_or("A worker");
    format!(
        "`{worker}` already works on issue #{}, so nothing new was started. Use `tell` to give it more.",
        card.issue.unwrap_or_default()
    )
}

/// The refusal for `spawn` when the issue is held: a worker (running or idle)
/// works on it, or a task for it waits in the queue. Says who holds it.
pub fn spawn_refusal(project: &Project, repo: usize, issue: u64) -> Option<String> {
    if let Some(card) = live_card(project, repo, issue) {
        return Some(taken_note(project, card));
    }
    let queued = project
        .queue
        .iter()
        .any(|i| i.repo == repo && i.issue == issue && i.waiting());
    queued.then(|| {
        let lead = project.lead_of(repo).map_or("The lead", |a| a.name.as_str());
        format!(
            "Issue #{issue} is already queued by `{lead}`, so nothing new was started. The app starts it when it may."
        )
    })
}

/// Puts a task in the queue. Queueing a waiting issue again replaces it.
pub fn add(project: &mut Project, item: Item) -> Result<(), String> {
    let (repo, issue) = (item.repo, item.issue);
    if item.after.contains(&issue) {
        return Err(format!("Issue #{issue} cannot come after itself."));
    }
    if let Some(note) = broken_note(project, repo, issue) {
        return Err(note);
    }
    if let Some(card) = live_card(project, repo, issue) {
        return Err(taken_note(project, card));
    }
    let old = project
        .queue
        .iter()
        .position(|old| old.repo == repo && old.issue == issue);
    match old {
        Some(at) if project.queue[at].cancelled => Err(format!(
            "The user cancelled issue #{issue}, so it was not queued."
        )),
        Some(at) if project.queue[at].merged => Err(format!(
            "Issue #{issue} is already merged, so it was not queued."
        )),
        Some(at) => {
            // Queueing again does not forget the failures.
            let old = &project.queue[at];
            let (failed, last_failure) = (old.failed, old.last_failure.clone());
            project.queue[at] = Item {
                failed,
                last_failure,
                ..item
            };
            Ok(())
        }
        None => {
            project.queue.push(item);
            Ok(())
        }
    }
}

/// A worker was started for this issue, by the queue or by `spawn`.
pub fn started(project: &mut Project, repo: usize, issue: u64, card: u64) {
    for item in &mut project.queue {
        if item.repo == repo && item.issue == issue {
            item.card = Some(card);
            item.held.clear();
            item.held_at = 0;
        }
    }
}

/// The waiting task for this issue was not started, for the reason `why`. It
/// is tried again after `RECHECK`. No attempt is used and no breaker opens.
pub fn hold(project: &mut Project, repo: usize, issue: u64, why: &str, now: u64) {
    for item in &mut project.queue {
        if item.repo == repo && item.issue == issue && item.waiting() {
            // Changing commit counts update the panel without notifying the
            // lead again during the same wait.
            if !item.held.is_empty() && item.told == item.held {
                item.told = why.trim().to_owned();
            }
            item.held = why.trim().to_owned();
            item.held_at = now;
        }
    }
}

/// Remembers a merged issue, also one that was never queued, so tasks that
/// come after it can start even when its card has left the board.
pub fn merged(project: &mut Project, repo: usize, issue: u64, title: &str) {
    let mut known = false;
    for item in &mut project.queue {
        if item.repo == repo && item.issue == issue {
            item.merged = true;
            item.task.clear();
            known = true;
        }
    }
    if !known {
        project.queue.push(Item {
            repo,
            issue,
            title: title.to_owned(),
            merged: true,
            ..Item::default()
        });
    }
}

/// The user cancelled the task on this card. Cancelling a leftover card does
/// not cancel an issue that another worker has now.
pub fn cancel(project: &mut Project, card_id: u64) -> bool {
    let Some(card) = project.cards.iter().find(|c| c.id == card_id) else {
        return false;
    };
    let Some(issue) = card.issue else {
        return false;
    };
    let (repo, title) = (card.repo, card.title.clone());
    let replaced = project.cards.iter().any(|other| {
        other.id != card_id
            && other.repo == repo
            && other.issue == Some(issue)
            && live(project, other)
    });
    if replaced {
        return false;
    }
    let mut known = false;
    let mut new = false;
    for item in &mut project.queue {
        if item.repo == repo && item.issue == issue {
            new |= !item.cancelled;
            item.cancelled = true;
            known = true;
        }
    }
    // Remembered also when it was never queued, to explain what waits on it.
    if !known {
        project.queue.push(Item {
            repo,
            issue,
            title,
            cancelled: true,
            ..Item::default()
        });
    }
    new || !known
}

/// Why a waiting item can never start as things are, in plain words.
pub fn blocked(project: &Project, item: &Item) -> Option<String> {
    if item.repo >= project.repos.len() {
        return Some("its repo is not in this project".to_owned());
    }
    if project.lead_of(item.repo).is_none() {
        return Some("its repo has no team lead".to_owned());
    }
    if !item.held.is_empty() {
        return Some(item.held.clone());
    }
    let merged = merged_issues(project);
    why(
        project,
        &merged,
        item,
        &mut vec![item.issue],
        &mut HashSet::new(),
    )
}

/// Follows the `after` issues. `chain` is the way here, to find cycles;
/// `fine` holds the issues already checked.
fn why(
    project: &Project,
    merged: &[(usize, u64)],
    item: &Item,
    chain: &mut Vec<u64>,
    fine: &mut HashSet<u64>,
) -> Option<String> {
    for &issue in &item.after {
        if fine.contains(&issue)
            || merged.contains(&(item.repo, issue))
            || live_card(project, item.repo, issue).is_some()
        {
            continue;
        }
        if let Some(at) = chain.iter().position(|n| *n == issue) {
            let mut ring: Vec<String> = chain[at..].iter().map(|n| format!("#{n}")).collect();
            ring.push(format!("#{issue}"));
            return Some(format!(
                "these tasks wait for each other: {}",
                ring.join(" -> ")
            ));
        }
        let Some(other) = project
            .queue
            .iter()
            .find(|o| o.repo == item.repo && o.issue == issue)
        else {
            return Some(format!("#{issue} is not queued, running or merged"));
        };
        if other.cancelled {
            return Some(format!("#{issue} was cancelled"));
        }
        if other.card.is_some() {
            return Some(format!("the worker for #{issue} failed or was removed"));
        }
        chain.push(issue);
        let inner = why(project, merged, other, chain, fine);
        chain.pop();
        if let Some(inner) = inner {
            return Some(if inner.starts_with("these tasks") {
                inner
            } else {
                format!("#{issue} is blocked, as {inner}")
            });
        }
        fine.insert(issue);
    }
    None
}

/// Tells each lead, once, about a queued task that became blocked.
pub fn report_blocked(project: &mut Project) {
    for at in 0..project.queue.len() {
        let item = &project.queue[at];
        let reason = if item.waiting() {
            blocked(project, item).unwrap_or_default()
        } else {
            String::new()
        };
        if reason == item.told {
            continue;
        }
        let (repo, issue) = (item.repo, item.issue);
        if !reason.is_empty() {
            let reason = reason.clone();
            let event = if reason == item.held {
                Event::Waits { issue, reason }
            } else {
                Event::Blocked { issue, reason }
            };
            events::tell_lead(project, repo, &event);
        }
        project.queue[at].told = reason;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(issue: u64, files: &[&str], after: &[u64]) -> Item {
        Item {
            issue,
            files: files.iter().map(|f| (*f).to_owned()).collect(),
            after: after.to_vec(),
            ..Item::default()
        }
    }

    fn running(issue: u64, files: &[&str]) -> Running {
        Running {
            repo: 0,
            issue: Some(issue),
            files: files.iter().map(|f| (*f).to_owned()).collect(),
        }
    }

    fn free(total: usize) -> Slots {
        Slots {
            total,
            repo: vec![usize::MAX, usize::MAX],
        }
    }

    fn issues(items: Vec<Item>) -> Vec<u64> {
        items.iter().map(|item| item.issue).collect()
    }

    #[test]
    fn nothing_starts_without_a_free_slot() {
        let queue = [item(1, &[], &[])];
        assert!(next_to_start(&queue, &[], &[], &free(0)).is_empty());
        let full_repo = Slots {
            total: 3,
            repo: vec![0],
        };
        assert!(next_to_start(&queue, &[], &[], &full_repo).is_empty());
        assert_eq!(issues(next_to_start(&queue, &[], &[], &free(1))), [1]);
    }

    #[test]
    fn after_tasks_must_all_be_merged() {
        let queue = [item(3, &[], &[1, 2])];
        assert!(next_to_start(&queue, &[], &[(0, 1)], &free(5)).is_empty());
        // The same number in another repo does not count.
        assert!(next_to_start(&queue, &[], &[(0, 1), (1, 2)], &free(5)).is_empty());
        let merged = [(0, 1), (0, 2)];
        assert_eq!(issues(next_to_start(&queue, &[], &merged, &free(5))), [3]);
    }

    #[test]
    fn a_task_waits_for_one_that_touches_the_same_files() {
        let queue = [item(2, &["src/UI.rs"], &[])];
        for files in [&["src/ui.rs"][..], &["src\\ui.rs"], &["./src/"]] {
            assert!(next_to_start(&queue, &[running(1, files)], &[], &free(5)).is_empty());
        }
        let other = [running(1, &["src/ui", "src/main.rs"])];
        assert_eq!(issues(next_to_start(&queue, &other, &[], &free(5))), [2]);
        // Two waiting tasks do not start together on one file.
        let both = [item(1, &["a.rs"], &[]), item(2, &["a.rs"], &[])];
        assert_eq!(issues(next_to_start(&both, &[], &[], &free(5))), [1]);
    }

    #[test]
    fn an_issue_never_gets_a_second_worker() {
        let queue = [item(1, &[], &[]), item(2, &[], &[]), item(2, &[], &[])];
        let now = [running(1, &[])];
        assert_eq!(issues(next_to_start(&queue, &now, &[], &free(5))), [2]);
        // A merged issue is not started again.
        assert!(next_to_start(&queue[..1], &[], &[(0, 1)], &free(5)).is_empty());
    }

    #[test]
    fn cancelled_and_started_items_stay_put() {
        let mut queue = [item(1, &[], &[]), item(2, &[], &[])];
        queue[0].cancelled = true;
        queue[1].card = Some(9);
        assert!(next_to_start(&queue, &[], &[], &free(5)).is_empty());
    }

    #[test]
    fn the_queue_order_is_kept_and_a_blocked_item_is_skipped() {
        let queue = [
            item(5, &[], &[]),
            item(4, &[], &[99]),
            item(3, &[], &[]),
            item(2, &[], &[]),
        ];
        assert_eq!(issues(next_to_start(&queue, &[], &[], &free(2))), [5, 3]);
    }

    #[test]
    fn a_project_remembers_merged_and_cancelled_issues() {
        let mut project = crate::demo::state().projects.remove(0);
        project.cards.clear();
        project.queue.clear();
        project.agents.retain(|a| matches!(a.role, Role::Chief));
        assert!(add(&mut project, item(2, &[], &[1])).is_ok());
        assert!(add(&mut project, item(3, &[], &[3])).is_err());
        assert!(ready(&project).is_empty());
        // Issue 1 was never queued; its merge still counts.
        merged(&mut project, 0, 1, "first");
        assert_eq!(issues(ready(&project)), [2]);
        assert!(add(&mut project, item(1, &[], &[])).is_err());
        project.queue[0].cancelled = true;
        assert!(ready(&project).is_empty());
        assert!(add(&mut project, item(2, &[], &[])).is_err());
    }

    /// A project with one lead and nothing on the board.
    fn bare() -> Project {
        let mut project = crate::demo::state().projects.remove(0);
        project.cards.clear();
        project.queue.clear();
        project
            .agents
            .retain(|a| matches!(a.role, Role::Chief | Role::Lead { .. }));
        for agent in &mut project.agents {
            agent.inbox.clear();
        }
        project
    }

    /// Reports twice, and returns what the lead heard.
    fn heard(project: &mut Project) -> Vec<String> {
        report_blocked(project);
        report_blocked(project);
        let lead = project.lead_of(0).unwrap();
        lead.inbox.iter().cloned().collect()
    }

    fn reason(project: &Project, at: usize) -> Option<String> {
        blocked(project, &project.queue[at])
    }

    #[test]
    fn a_cancelled_dependency_blocks_and_the_lead_hears_it_once() {
        let mut project = bare();
        add(&mut project, item(1, &[], &[])).unwrap();
        add(&mut project, item(2, &[], &[1])).unwrap();
        assert!(heard(&mut project).is_empty());
        project.queue[0].cancelled = true;
        assert_eq!(reason(&project, 1).unwrap(), "#1 was cancelled");
        let mail = heard(&mut project);
        assert_eq!(mail.len(), 1);
        assert!(mail[0].contains("#2 is blocked: #1 was cancelled"));
    }

    #[test]
    fn an_unknown_dependency_blocks_also_through_another_task() {
        let mut project = bare();
        add(&mut project, item(2, &[], &[99])).unwrap();
        add(&mut project, item(3, &[], &[2])).unwrap();
        assert_eq!(
            reason(&project, 0).unwrap(),
            "#99 is not queued, running or merged"
        );
        assert_eq!(
            reason(&project, 1).unwrap(),
            "#2 is blocked, as #99 is not queued, running or merged"
        );
        assert_eq!(heard(&mut project).len(), 2);
        // Merged work unblocks both.
        merged(&mut project, 0, 99, "old");
        assert_eq!(reason(&project, 1), None);
        assert_eq!(heard(&mut project).len(), 2);
        assert!(project.queue[0].told.is_empty());
    }

    #[test]
    fn a_cycle_blocks() {
        let mut project = bare();
        add(&mut project, item(1, &[], &[2])).unwrap();
        add(&mut project, item(2, &[], &[1])).unwrap();
        assert_eq!(
            reason(&project, 0).unwrap(),
            "these tasks wait for each other: #1 -> #2 -> #1"
        );
        assert_eq!(heard(&mut project).len(), 2);
        assert!(ready(&project).is_empty());
    }

    #[test]
    fn a_paused_worker_keeps_its_slot_until_it_gives_up() {
        let mut project = crate::demo::state().projects.remove(0);
        project.max_running = 1;
        project
            .agents
            .retain(|a| matches!(a.role, Role::Worker { .. }));
        project.agents.truncate(1);
        let worker = &mut project.agents[0];
        worker.busy = false;
        worker.needs_user = false;
        worker.inbox.push_back("task".to_owned());
        worker.resume.paused_until = u64::MAX;
        assert_eq!(slots(&project).total, 0);
        project.agents[0].needs_user = true;
        assert_eq!(slots(&project).total, 1);
        // So does one the user stopped, whatever mail waits for it.
        let worker = &mut project.agents[0];
        worker.needs_user = false;
        crate::resume::user_stopped(worker);
        assert_eq!(slots(&project).total, 1);
    }

    #[test]
    fn an_ended_worker_holds_no_slot() {
        let mut project = crate::demo::state().projects.remove(0);
        project.max_running = 1;
        project
            .agents
            .retain(|a| matches!(a.role, Role::Worker { .. }));
        project.agents.truncate(1);
        let id = project.agents[0].id;
        // Ended before its folder was made.
        project.agents[0].ready = false;
        project.agents[0].busy = false;
        assert_eq!(slots(&project).total, 0);
        let card = project.cards.iter_mut().find(|c| c.worker == id).unwrap();
        card.marks.ended = Some(crate::card_tools::Ended {
            outcome: crate::card_tools::Outcome::Failed,
            summary: "x".to_owned(),
            column: 5,
            cancelled_issue: false,
        });
        assert_eq!(slots(&project).total, 1);
    }

    #[test]
    fn a_saved_item_with_missing_fields_loads() {
        let item: Item = serde_json::from_str("{\"issue\":4}").unwrap();
        assert_eq!(item.issue, 4);
        assert!(item.waiting());
        assert_eq!(item.failed, 0);
        assert!(item.last_failure.is_empty());
        assert!(item.held.is_empty());
    }

    #[test]
    fn a_held_task_uses_no_attempt_and_waits_before_it_is_tried_again() {
        let mut project = bare();
        add(&mut project, item(1, &[], &[])).unwrap();
        let why = "its base `main` is 2 commits behind origin/main";
        hold(&mut project, 0, 1, why, 1_000);
        let held = &project.queue[0];
        assert_eq!((held.failed, held.waiting()), (0, true));
        assert!(ready_at(&project, 1_000 + RECHECK - 1).is_empty());
        assert_eq!(issues(ready_at(&project, 1_000 + RECHECK)), [1]);
        // The queue says why, and the lead hears it once.
        assert_eq!(reason(&project, 0).unwrap(), why);
        let mail = heard(&mut project);
        assert_eq!(mail.len(), 1);
        assert!(mail[0].contains(&format!("#1 was not started: {why}.")));
        hold(&mut project, 0, 1, "now three commits behind", 1_120);
        assert_eq!(heard(&mut project).len(), 1);
        assert_eq!(
            reason(&project, 0).as_deref(),
            Some("now three commits behind")
        );
        // An up-to-date base starts it, and the reason is gone.
        started(&mut project, 0, 1, 42);
        assert!(project.queue[0].held.is_empty());
        assert_eq!(project.queue[0].failed, 0);
        // A cancelled task is never held, so never tried again.
        project.queue[0].card = None;
        project.queue[0].cancelled = true;
        hold(&mut project, 0, 1, why, 2_000);
        assert!(project.queue[0].held.is_empty());
    }

    /// A project whose queued task #7 a worker has now. Returns its card.
    fn attempt() -> (Project, u64) {
        let mut project = crate::demo::state().projects.remove(0);
        project.queue.clear();
        let at = project
            .cards
            .iter()
            .position(|c| project.agent(c.worker).is_some())
            .unwrap();
        let card = &mut project.cards[at];
        card.pr = None;
        card.done = false;
        card.finished = Some(false);
        card.merged = false;
        card.marks.ended = None;
        card.issue = Some(7);
        let (id, repo, worker) = (card.id, card.repo, card.worker);
        project.agent_mut(worker).unwrap().stopped_by_user = false;
        project.queue.push(Item {
            repo,
            issue: 7,
            task: "do it".to_owned(),
            card: Some(id),
            ..Item::default()
        });
        (project, id)
    }

    #[test]
    fn the_third_failure_opens_the_breaker_and_keeps_the_reason() {
        let (mut project, card) = attempt();
        let repo = project.queue[0].repo;
        for (tries, why) in [(1, "first"), (2, "second")] {
            let failure = attempt_failed(&mut project, card, why);
            assert_eq!(failure, Some(Failure::Retry { tries }));
            // Back in the queue; the next start is a new attempt.
            assert!(project.queue[0].waiting());
            assert_eq!(project.queue[0].last_failure, why);
            project.queue[0].card = Some(card);
        }
        let failure = attempt_failed(&mut project, card, " the worker ended without a word ");
        assert_eq!(failure, Some(Failure::Broken));
        let item = &project.queue[0];
        // The card stays with the task, so the user sees it.
        assert_eq!(item.card, Some(card));
        assert!(broken_card(&project, card));
        assert_eq!(
            item.broken_line(),
            "Failed 3 times. Last reason: the worker ended without a word."
        );
        let note = broken_note(&project, repo, 7).unwrap();
        assert!(note.contains("failed 3 times (last: the worker ended without a word)"));
        // No fourth count, no new start, and the queue cannot get around it.
        assert_eq!(attempt_failed(&mut project, card, "again"), None);
        assert_eq!(project.queue[0].failed, MAX_FAILURES);
        assert!(ready(&project).is_empty());
        let again = Item {
            repo,
            issue: 7,
            task: "do it".to_owned(),
            ..Item::default()
        };
        assert_eq!(add(&mut project, again), Err(note));
    }

    #[test]
    fn a_user_stop_or_an_old_attempt_is_not_counted() {
        let (mut project, card) = attempt();
        let worker = project.cards.iter().find(|c| c.id == card).unwrap().worker;
        crate::resume::user_stopped(project.agent_mut(worker).unwrap());
        assert_eq!(attempt_failed(&mut project, card, "stopped"), None);
        crate::resume::user_wrote(project.agent_mut(worker).unwrap());
        // A newer attempt has the task: the old card no longer counts.
        project.queue[0].card = Some(card + 1_000);
        assert_eq!(attempt_failed(&mut project, card, "late"), None);
        assert_eq!(project.queue[0].failed, 0);
        assert!(project.queue[0].last_failure.is_empty());
    }

    #[test]
    fn only_the_user_closes_the_breaker() {
        let (mut project, card) = attempt();
        let repo = project.queue[0].repo;
        for _ in 0..MAX_FAILURES {
            project.queue[0].card = Some(card);
            attempt_failed(&mut project, card, "no folder");
        }
        assert!(project.queue[0].broken());
        reopen(&mut project, card);
        let item = &project.queue[0];
        assert_eq!((item.failed, item.last_failure.as_str()), (0, ""));
        assert!(broken_note(&project, repo, 7).is_none());
    }

    #[test]
    fn turns_cut_by_restarts_count_and_say_so() {
        let (mut project, card) = attempt();
        assert!(!count_restart(&mut project, card));
        assert!(!count_restart(&mut project, card));
        assert!(count_restart(&mut project, card));
        assert_eq!(project.queue[0].last_failure, RESTART);
        // Open now: it is not counted again.
        assert!(!count_restart(&mut project, card));
        assert_eq!(project.queue[0].failed, MAX_FAILURES);
    }
}
