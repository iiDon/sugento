//! The one true state of an agent and its card, in plain words.
//!
//! `derive` is pure: it only looks at the facts it is given. The rest of this
//! file collects those facts from a project.

use crate::card_tools::Outcome;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::model::{Agent, Card, Kind, PrInfo, Project, Role, Who, now};

/// A finished worker's pull request is looked for this long before the task
/// counts as done without one.
const PR_GRACE: u64 = 60;

/// Everything the state depends on.
#[derive(Clone, Copy, Default, Debug)]
pub struct Facts<'a> {
    /// The card's folder was removed.
    pub folder_gone: bool,
    /// Its lead ended the task.
    pub ended: Option<Outcome>,
    /// The folder of a new worker is still being made.
    pub setting_up: bool,
    /// A turn is running.
    pub running: bool,
    /// Messages are waiting for the next turn.
    pub queued: bool,
    /// What the running turn is doing.
    pub step: &'a str,
    /// Unix seconds of the last thing it did; 0 if nothing yet.
    pub last_activity: u64,
    /// Unix seconds when a usage limit pause ends; 0 when not paused.
    pub paused_until: u64,
    /// Why the last turn failed.
    pub error: Option<&'a str>,
    /// A question the agent really asked the user.
    pub question: Option<&'a str>,
    /// It belongs to a task card.
    pub task: bool,
    pub pr: Option<&'a PrInfo>,
    /// The worker said `done`.
    pub done: bool,
    /// Since when the card waits; used while looking for the pull request.
    pub done_at: u64,
    /// The last turn ended with a message to the one it reports to.
    pub reported: bool,
    /// Who that is; empty for the orchestrator.
    pub boss: &'a str,
    /// The user stopped the last turn.
    pub stopped_by_user: bool,
    /// Its pull request merged, but the worker stays.
    pub kept: bool,
    /// Reminded too often with no sign of life; its lead has been told.
    pub lost: bool,
    /// Lost, and passed up to the user.
    pub lost_to_user: bool,
    pub now: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Its folder was removed.
    Closed,
    /// Its lead ended the task.
    Ended(Outcome),
    Working {
        step: String,
        /// Seconds since the last activity; none while it waits to start.
        quiet: Option<u64>,
    },
    /// The pull request waits for a review.
    WaitingForReview,
    ChecksRunning {
        passed: u32,
        total: u32,
    },
    /// A usage limit; it continues by itself at this time.
    Paused {
        until: u64,
    },
    /// One plain sentence; the user can retry.
    Failed(String),
    NeedsAnswer {
        question: String,
        yes_no: bool,
    },
    /// The turn ended without `done` or a report. Says why.
    StoppedEarly(String),
    /// The user pressed Stop before the task was finished.
    StoppedByUser,
    /// Quiet after every reminder. Its boss decides what happens next.
    Lost {
        boss: String,
    },
    /// Lost, and the lead and the orchestrator did not act: the user decides.
    LostToUser,
    /// Told another agent something and waits for it.
    WaitingFor {
        name: String,
        /// Unix seconds; 0 if unknown.
        since: u64,
    },
    /// Finished. `ready` means its pull request can be merged.
    Done {
        ready: bool,
    },
    /// An orchestrator or lead with nothing to do.
    Idle,
}

pub fn derive(facts: &Facts) -> State {
    if let Some(outcome) = facts.ended {
        return State::Ended(outcome);
    }
    if facts.folder_gone {
        return State::Closed;
    }
    // The user's Stop wins: no question, failure or pause after it.
    let stopped = facts.stopped_by_user;
    // A failed or paused turn never asks for an answer.
    let paused = !stopped && facts.paused_until > facts.now;
    if !stopped
        && facts.error.is_none()
        && !paused
        && let Some(question) = facts.question
    {
        return State::NeedsAnswer {
            question: question.to_owned(),
            yes_no: is_yes_no(question),
        };
    }
    if facts.running {
        let step = if facts.step.is_empty() {
            "Thinking"
        } else {
            facts.step
        };
        return State::Working {
            step: step.to_owned(),
            quiet: (facts.last_activity > 0).then(|| facts.now.saturating_sub(facts.last_activity)),
        };
    }
    if paused {
        if facts.paused_until == u64::MAX {
            return State::Failed("It is still over the usage limit after many tries.".to_owned());
        }
        return State::Paused {
            until: facts.paused_until,
        };
    }
    let waiting = |step: &str| State::Working {
        step: step.to_owned(),
        quiet: None,
    };
    // A failure stays on screen until a new turn starts.
    if !stopped && let Some(error) = facts.error {
        return State::Failed(plain(error));
    }
    if facts.setting_up {
        return waiting("Setting up");
    }
    if facts.queued {
        return waiting("Waiting to start");
    }
    // The merged pull request says nothing about what the worker still has.
    if facts.kept {
        return State::Idle;
    }
    if let Some(pr) = facts.pr {
        return pull_request(pr);
    }
    if facts.done {
        if facts.now.saturating_sub(facts.done_at) < PR_GRACE {
            return waiting("Looking for the pull request");
        }
        return State::Done { ready: false };
    }
    // Below error, setup, queue, pull request and done: they say more.
    if !stopped && facts.lost && facts.task {
        if facts.lost_to_user {
            return State::LostToUser;
        }
        return State::Lost {
            boss: facts.boss.to_owned(),
        };
    }
    let waits_for = || State::WaitingFor {
        name: facts.boss.to_owned(),
        since: facts.last_activity,
    };
    let reported = !stopped && facts.reported && !facts.boss.is_empty();
    if !facts.task {
        return if reported { waits_for() } else { State::Idle };
    }
    if stopped {
        return State::StoppedByUser;
    }
    if reported {
        return waits_for();
    }
    State::StoppedEarly("It ended without saying it finished.".to_owned())
}

fn pull_request(pr: &PrInfo) -> State {
    let failed = |why: &str| State::Failed(why.to_owned());
    if pr.state == "CLOSED" {
        failed("The pull request was closed without merging.")
    } else if pr.checks_failed > 0 {
        failed("A check failed on the pull request.")
    } else if pr.review == "CHANGES_REQUESTED" {
        failed("The reviewer asked for changes.")
    } else if pr.mergeable == "CONFLICTING" {
        failed("The pull request has a merge conflict.")
    } else if pr.checks_passed < pr.checks_total {
        State::ChecksRunning {
            passed: pr.checks_passed,
            total: pr.checks_total,
        }
    } else if pr.review == "REVIEW_REQUIRED" {
        State::WaitingForReview
    } else {
        State::Done { ready: true }
    }
}

/// One plain sentence for a turn's error: its first line, not too long.
fn plain(error: &str) -> String {
    const MOST: usize = 120;
    let line = error.lines().next().unwrap_or_default().trim();
    if line.is_empty() {
        return "The last turn failed.".to_owned();
    }
    let mut short: String = line.chars().take(MOST).collect();
    if line.chars().count() > MOST {
        short.push('…');
    }
    short
}

/// Can the question be answered with "yes" or "no"?
fn is_yes_no(question: &str) -> bool {
    let text = question.trim().to_lowercase();
    let Some(text) = text.strip_suffix('?') else {
        return false;
    };
    let last = text.rsplit(['.', '!', '?', '\n']).next().unwrap_or(text);
    const STARTS: [&str; 17] = [
        "may", "can", "could", "should", "shall", "is", "are", "am", "do", "does", "did", "will",
        "would", "has", "have", "ok", "okay",
    ];
    let first = last.split([' ', ',']).find(|word| !word.is_empty());
    first.is_some_and(|word| STARTS.contains(&word)) && !last.contains(" or ")
}

/// Who is needed, in the three ways the app says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attention {
    /// The user was asked a question. Nothing else is called "Needs you".
    NeedsYou,
    /// It waits for another agent. The user has nothing to do.
    Waiting,
    /// Something failed or stopped.
    Problem,
}

impl State {
    /// The one place that says who is needed, and why.
    pub fn attention(&self) -> Option<Attention> {
        match self {
            State::NeedsAnswer { .. } | State::LostToUser => Some(Attention::NeedsYou),
            State::WaitingFor { .. } | State::Lost { .. } => Some(Attention::Waiting),
            State::Failed(_) | State::StoppedEarly(_) | State::Paused { .. } => {
                Some(Attention::Problem)
            }
            _ => None,
        }
    }

    /// Does the user have to answer?
    /// This is the rule of the needs-you column too, so the header and the
    /// column counts cannot disagree.
    pub fn needs_you(&self) -> bool {
        self.kind() == Kind::NeedsYou
    }

    /// A problem an agent should look at: failed, or stopped early.
    pub fn is_problem(&self) -> bool {
        self.attention() == Some(Attention::Problem)
    }

    /// The column of a card in this state.
    pub fn kind(&self) -> Kind {
        match self {
            State::Closed | State::Ended(_) => Kind::Shipped,
            // Only a real decision for the user, or their own stop, goes here.
            // A problem an agent can fix stays in its working column, with
            // the problem as its text.
            State::NeedsAnswer { .. } | State::StoppedByUser | State::LostToUser => Kind::NeedsYou,
            State::WaitingForReview | State::ChecksRunning { .. } => Kind::InReview,
            State::Working { step, .. } if step == "Looking for the pull request" => Kind::InReview,
            State::Done { .. } => Kind::Ready,
            _ => Kind::Working,
        }
    }

    /// Like `text`, with the time where a narrow card does not cut it off.
    pub fn card_text(&self, offset: i64) -> String {
        match self {
            State::Working {
                step,
                quiet: Some(secs),
            } => format!("{} ago · {step}", span(*secs)),
            other => other.text(offset),
        }
    }

    /// The short text for a card or an agent. `offset` is the local time
    /// zone in seconds.
    pub fn text(&self, offset: i64) -> String {
        match self {
            State::Closed => crate::words::CLOSED.to_owned(),
            State::Ended(outcome) => format!("Ended: {}", outcome.word().to_lowercase()),
            State::Working { step, quiet: None } => step.clone(),
            State::Working {
                step,
                quiet: Some(secs),
            } => format!("{step} · last activity {} ago", span(*secs)),
            State::WaitingForReview => "Waiting for review".to_owned(),
            State::ChecksRunning { passed, total } => {
                format!("Checks running: {passed} of {total} passed")
            }
            State::Paused { until } => format!(
                "Problem: usage limit, retrying at {}",
                clock(*until, offset)
            ),
            State::Failed(why) | State::StoppedEarly(why) => format!("Problem: {why}"),
            State::NeedsAnswer { .. } => "Needs you".to_owned(),
            State::StoppedByUser => "Stopped by you".to_owned(),
            State::Lost { boss } if boss.is_empty() => "Lost: no reply to reminders".to_owned(),
            State::LostToUser => "Lost: no reply to reminders. You act next".to_owned(),
            State::Lost { boss } => format!("Lost: no reply to reminders. {boss} acts next"),
            State::WaitingFor { name, since: 0 } => format!("Waiting for {name}"),
            State::WaitingFor { name, since } => {
                format!("Waiting for {name} since {}", clock(*since, offset))
            }
            State::Done { ready: true } => "Done: ready to merge".to_owned(),
            State::Done { ready: false } => "Done".to_owned(),
            State::Idle => "Ready".to_owned(),
        }
    }
}

/// A time as HH:MM in the local zone.
fn clock(at: u64, offset: i64) -> String {
    let day = (at as i64 + offset).rem_euclid(86_400);
    format!("{:02}:{:02}", day / 3600, day % 3600 / 60)
}

fn span(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        _ => format!("{}h", secs / 3600),
    }
}

/// Each count keeps its meaning so the UI can highlight just the alerts.
pub fn summary_parts(states: &[State]) -> Vec<(String, Option<Attention>)> {
    let count = |wanted: fn(&State) -> bool| states.iter().filter(|s| wanted(s)).count();
    let parts = [
        (
            count(|s| matches!(s, State::Working { .. })),
            "working",
            None,
        ),
        (
            count(|s| matches!(s, State::WaitingForReview | State::ChecksRunning { .. })),
            "waiting for review",
            None,
        ),
        (
            count(|s| s.attention() == Some(Attention::Waiting)),
            "waiting for an agent",
            Some(Attention::Waiting),
        ),
        (
            count(State::is_problem),
            "with a problem",
            Some(Attention::Problem),
        ),
    ];
    let mut line: Vec<_> = parts
        .into_iter()
        .filter(|(many, _, _)| *many > 0)
        .map(|(many, what, alert)| (format!("{many} {what}"), alert))
        .collect();
    line.push(match count(State::needs_you) {
        // Alone on the line, it starts it.
        0 if line.is_empty() => ("Nothing needs you".to_owned(), None),
        0 => ("nothing needs you".to_owned(), None),
        1 => ("1 needs you".to_owned(), Some(Attention::NeedsYou)),
        many => (format!("{many} need you"), Some(Attention::NeedsYou)),
    });
    line
}

#[cfg(test)]
pub fn summary(states: &[State]) -> String {
    summary_parts(states)
        .into_iter()
        .map(|(words, _)| words)
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The last entry that says why the agent stopped: its question, or a failure.
fn last_stop(agent: &Agent) -> Option<Result<&str, &str>> {
    agent.transcript.iter().rev().find_map(|entry| {
        let text = entry.text.as_str();
        match entry.who {
            Who::Agent => text.strip_prefix("Needs you: ").map(Ok),
            Who::System => text
                .strip_prefix("The turn failed: ")
                .or_else(|| text.strip_prefix("Could not create the worktree: "))
                // Given up after a usage limit.
                .or_else(|| text.starts_with("Failed: limit").then_some(text))
                .map(Err),
            _ => None,
        }
    })
}

/// The question the agent is really waiting on.
pub fn question(agent: &Agent) -> Option<&str> {
    if !agent.needs_user {
        return None;
    }
    match last_stop(agent) {
        Some(Ok(question)) => Some(question),
        _ => None,
    }
}

fn agent_facts<'a>(project: &'a Project, agent: &'a Agent, now: u64) -> Facts<'a> {
    let boss = project
        .parent_of(agent.id)
        .and_then(|id| project.agent(id))
        .map_or("", |boss| match boss.role {
            Role::Chief => "the orchestrator",
            _ => boss.name.as_str(),
        });
    // A lost worker is passed up: the lead, then the orchestrator.
    let boss = if agent.resume.escalated == 1 {
        "the orchestrator"
    } else {
        boss
    };
    Facts {
        boss,
        running: agent.busy,
        // Mail waiting for a stopped agent is not work: nothing runs it.
        queued: !agent.inbox.is_empty() && !agent.stopped_by_user,
        step: &agent.activity,
        last_activity: agent.transcript.last().map_or(0, |entry| entry.at),
        error: (!agent.error.is_empty()).then_some(agent.error.as_str()),
        question: question(agent),
        reported: agent.reported,
        paused_until: agent.resume.paused_until,
        stopped_by_user: agent.stopped_by_user,
        kept: !agent.kept.is_empty(),
        lost: agent.resume.lost,
        lost_to_user: agent.resume.lost && agent.resume.escalated >= 2,
        now,
        ..Facts::default()
    }
}

fn card_facts<'a>(project: &'a Project, card: &'a Card, now: u64) -> Facts<'a> {
    let worker = project.agent(card.worker);
    let mut facts = worker
        .map(|worker| agent_facts(project, worker, now))
        .unwrap_or(Facts {
            now,
            ..Facts::default()
        });
    facts.folder_gone = card.closed;
    // A merged card or one with no folder has nothing left to act on.
    facts.lost_to_user &= !card.merged && !card.closed;
    facts.ended = card.marks.ended.as_ref().map(|ended| ended.outcome);
    facts.setting_up = worker.is_some_and(|a| !a.ready);
    facts.task = true;
    facts.pr = card.pr.as_ref();
    facts.done = card.is_finished();
    facts.done_at = card.updated;
    facts
}

/// A card that sits in the needs-you column, or has a problem whose fixer is
/// an agent: nobody is working on it.
pub fn stalled(project: &Project, card: &Card) -> bool {
    let state = of_card(project, card);
    // A rate-limit pause is no problem to chase: it retries by itself.
    card.kind == Kind::NeedsYou || (state.is_problem() && !matches!(state, State::Paused { .. }))
}

pub fn of_card(project: &Project, card: &Card) -> State {
    of_card_at(project, card, now())
}

pub fn of_card_at(project: &Project, card: &Card, now: u64) -> State {
    let state = derive(&card_facts(project, card, now));
    // The app reviews an idle author's PR. A green GitHub snapshot alone
    // must not put it back in Ready while that review is unresolved.
    if matches!(state, State::Done { ready: true })
        && let Some(pr) = card.pr.as_ref().filter(|pr| pr.state == "OPEN")
    {
        let review = &card.review;
        let current = review.pr == pr.number;
        if current && review.running {
            return State::WaitingForReview;
        }
        if current
            && matches!(
                review.verdict,
                crate::review::Verdict::Findings | crate::review::Verdict::Failed
            )
        {
            return State::Failed(review.word().to_owned());
        }
        // A repository without CI can still complete its own review.
        if pr.checks_total == 0
            && !(current && review.checks == 0 && review.verdict == crate::review::Verdict::Clean)
        {
            return State::WaitingForReview;
        }
    }
    state
}

/// A worker's state is its card's state.
pub fn of_agent(project: &Project, agent: &Agent) -> State {
    if let Role::Worker { card, .. } = agent.role
        && let Some(card) = project.cards.iter().find(|c| c.id == card)
    {
        return of_card(project, card);
    }
    derive(&agent_facts(project, agent, now()))
}

/// The status line counts working cards. Questions, waits and problems
/// from the orchestrator and leads still belong in the summary.
pub fn of_project(project: &Project) -> Vec<State> {
    of_part(project, None)
}

/// How many wait for the user's answer, in the project or in one repo. Every
/// number that says "needs you" comes from here.
pub fn needs_you_count(project: &Project, repo: Option<usize>) -> usize {
    of_part(project, repo)
        .iter()
        .filter(|state| state.needs_you())
        .count()
}

/// `of_project`, or one repo's part of it, without the orchestrator.
fn of_part(project: &Project, repo: Option<usize>) -> Vec<State> {
    let cards = project
        .cards
        .iter()
        .filter(|c| !c.is_over() && repo.is_none_or(|repo| c.repo == repo))
        .map(|c| {
            let state = of_card(project, c);
            // Count a busy worker once, where its card is actually shown.
            // A lead may have selected a different column for this stage.
            if matches!(state, State::Working { .. }) {
                let kind = project.column_for(c).map_or(c.kind, |column| column.kind);
                match kind {
                    Kind::InReview => return State::WaitingForReview,
                    Kind::Ready => return State::Done { ready: true },
                    _ => {}
                }
            }
            state
        });
    let bosses = project
        .agents
        .iter()
        .filter(|a| match a.role {
            Role::Worker { .. } => false,
            Role::Lead { repo: theirs } => repo.is_none_or(|repo| theirs == repo),
            Role::Chief => repo.is_none(),
        })
        .map(|a| derive(&agent_facts(project, a, now())))
        .filter(|state| !matches!(state, State::Working { .. }));
    cards.chain(bosses).collect()
}

/// Judges once, for cards saved before `finished` was kept, whether the
/// worker had already sent its report: its lead's chat has a message from it,
/// and no failure or open question came after.
pub fn mark_finished(project: &mut Project) {
    for index in 0..project.cards.len() {
        let card = &project.cards[index];
        if card.finished.is_some() {
            continue;
        }
        let finished = !card.merged
            && card.pr.is_none()
            && project.agent(card.worker).is_some_and(|worker| {
                let reported_at = project.lead_of(card.repo).and_then(|lead| {
                    lead.transcript
                        .iter()
                        .rev()
                        .find(|e| matches!(&e.who, Who::From(name) if *name == worker.name))
                        .map(|e| e.at)
                });
                let failed_at = worker
                    .transcript
                    .iter()
                    .rev()
                    .find(|e| {
                        e.who == Who::System
                            && (e.text.starts_with("The turn failed: ")
                                || e.text.starts_with("Failed: limit"))
                    })
                    .map(|e| e.at);
                worker.error.is_empty()
                    && !worker.stopped_by_user
                    && question(worker).is_none()
                    && (worker.reported
                        || reported_at.is_some_and(|sent| failed_at.is_none_or(|at| at < sent)))
            });
        project.cards[index].finished = Some(finished);
    }
}

/// Drops "needs your answer" flags that no real question stands behind, such
/// as the ones older versions set after a failed turn.
pub fn clear_stale(project: &mut Project) {
    for agent in &mut project.agents {
        // One that gave up on a usage limit really does wait for the user.
        if agent.needs_user && agent.resume.paused_until != u64::MAX && question(agent).is_none() {
            agent.needs_user = false;
            if agent.error.is_empty()
                && let Some(Err(error)) = last_stop(agent)
            {
                agent.error = error.to_owned();
            }
        }
    }
    for card in &mut project.cards {
        card.needs_user = project
            .agents
            .iter()
            .any(|a| a.id == card.worker && a.needs_user && a.error.is_empty());
    }
}

/// A folder must stay missing this long, over two checks, to close its card.
const GONE_AFTER: u64 = 180;

/// What a look at a card's folder found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    There,
    Missing,
    /// The repo cannot be reached (say, an unplugged drive), so this says
    /// nothing about the folder.
    Unknown,
}

/// Looks at one folder. This reads the disk: never call it on the UI thread.
pub fn look(worktree: &Path, repo: &Path) -> Seen {
    match std::fs::metadata(worktree) {
        Ok(found) if found.is_dir() => Seen::There,
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Seen::Unknown,
        _ if repo.is_dir() => Seen::Missing,
        _ => Seen::Unknown,
    }
}

/// The folders to look at, as (worktree, repo): those of unfinished cards,
/// and of closed ones, which may come back.
pub fn folders(project: &Project) -> Vec<(PathBuf, PathBuf)> {
    project
        .cards
        .iter()
        .filter(|c| c.closed || unfinished(project, c))
        .filter_map(|c| Some((c.worktree.clone(), project.repos.get(c.repo)?.path.clone())))
        .collect()
}

/// A card with a worker and a folder, whose task is still going on, or whose
/// worker was kept after the merge. Only such a card can be closed.
fn unfinished(project: &Project, card: &Card) -> bool {
    !card.merged
        && !card.worktree.as_os_str().is_empty()
        // A folder that is still being made is not "removed".
        && project.agent(card.worker).is_some_and(|a| {
            a.ready
                && if pr_merged(card) {
                    !a.kept.is_empty()
                } else {
                    !card.is_finished() && !matches!(of_card(project, card), State::Done { .. })
                }
        })
}

fn pr_merged(card: &Card) -> bool {
    card.pr.as_ref().is_some_and(|pr| pr.state == "MERGED")
}

/// Takes in what the last look at the folders found. A card closes when its
/// folder was missing on two checks some minutes apart and its worker is not
/// running; it opens again when the folder is back. The worker and its chat
/// stay either way. `missing` remembers when each folder was first missed.
pub fn check_folders(
    project: &mut Project,
    seen: &HashMap<PathBuf, Seen>,
    missing: &mut HashMap<PathBuf, u64>,
    now: u64,
) {
    for index in 0..project.cards.len() {
        let card = &project.cards[index];
        let (id, closed) = (card.id, card.closed);
        match seen.get(&card.worktree) {
            Some(Seen::There) => {
                missing.remove(&card.worktree);
                if closed {
                    reopen(project, id);
                }
            }
            Some(Seen::Unknown) => {
                missing.remove(&card.worktree);
            }
            Some(Seen::Missing) => {
                let first = *missing.entry(card.worktree.clone()).or_insert(now);
                let running = project.agent(card.worker).is_some_and(|a| a.busy);
                if !closed
                    && !running
                    && now.saturating_sub(first) >= GONE_AFTER
                    && unfinished(project, card)
                {
                    close(project, id);
                }
            }
            None => {}
        }
    }
}

/// Archives a card: it rests with the finished ones and runs no turns.
fn close(project: &mut Project, id: u64) {
    let Some(card) = project.cards.iter_mut().find(|c| c.id == id) else {
        return;
    };
    card.closed = true;
    // A closed card rests with the merged ones.
    card.merged = true;
    card.needs_user = false;
    card.updated = now();
    let (repo, issue, title) = (card.repo, card.issue, card.title.clone());
    let (worker, done) = (card.worker, pr_merged(card));
    // Why it was kept after the merge no longer matters.
    if let Some(agent) = project.agent_mut(worker) {
        agent.kept.clear();
    }
    // Like a removed card: its queued task is not started again. Remember
    // whether that was our doing, to undo it later.
    let cancelled = |project: &Project| {
        project
            .queue
            .iter()
            .any(|i| i.repo == repo && Some(i.issue) == issue && i.cancelled)
    };
    let before = cancelled(project);
    // A merged task is done, not cancelled.
    if !done {
        crate::queue::cancel(project, id);
    }
    let ours = !before && cancelled(project);
    if let Some(card) = project.cards.iter_mut().find(|c| c.id == id) {
        card.reopen_issue = ours;
    }
    tell_lead(
        project,
        repo,
        format!("The task \"{title}\" was closed: its folder was removed."),
        Some(format!(
            "The task \"{title}\" ended: its work folder was deleted."
        )),
    );
}

/// Undoes a close. False when another worker has its task or folder now.
pub fn reopen(project: &mut Project, id: u64) -> bool {
    let Some(card) = project.cards.iter().find(|c| c.id == id && c.closed) else {
        return false;
    };
    let (repo, issue, title) = (card.repo, card.issue, card.title.clone());
    let taken = pr_merged(card)
        || project.agent(card.worker).is_none()
        || project.cards.iter().any(|other| {
            other.id != id
                && !other.merged
                && (other.worktree == card.worktree
                    || (other.repo == repo && issue.is_some() && other.issue == issue))
        });
    if taken {
        return false;
    }
    let (worker, ours) = (card.worker, card.reopen_issue);
    if let Some(card) = project.cards.iter_mut().find(|c| c.id == id) {
        card.closed = false;
        card.merged = false;
        card.marks.archived = false;
        card.reopen_issue = false;
        card.updated = now();
    }
    if ours {
        for item in &mut project.queue {
            if item.repo == repo && Some(item.issue) == issue {
                item.cancelled = false;
                item.card = Some(id);
            }
        }
    }
    if let Some(agent) = project.agent_mut(worker) {
        agent.error.clear();
    }
    tell_lead(
        project,
        repo,
        format!("The task \"{title}\" is open again."),
        None,
    );
    true
}

fn tell_lead(project: &mut Project, repo: usize, text: String, display: Option<String>) {
    if let Some(lead) = project.lead_of(repo).map(|a| a.id)
        && let Some(lead) = project.agent_mut(lead)
    {
        lead.notes.push(format!("[from system] {text}"));
        lead.push(Who::System, display.unwrap_or(text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 100_000;

    fn pr(change: impl FnOnce(&mut PrInfo)) -> PrInfo {
        let mut pr = PrInfo {
            number: 1,
            branch: "b".into(),
            state: "OPEN".into(),
            review: String::new(),
            mergeable: "MERGEABLE".into(),
            checks_total: 3,
            checks_passed: 3,
            checks_failed: 0,
        };
        change(&mut pr);
        pr
    }

    fn task() -> Facts<'static> {
        Facts {
            task: true,
            now: NOW,
            ..Facts::default()
        }
    }

    fn failed(why: &str) -> State {
        State::Failed(why.to_owned())
    }

    fn working(step: &str, quiet: Option<u64>) -> State {
        State::Working {
            step: step.to_owned(),
            quiet,
        }
    }

    fn stopped() -> State {
        State::StoppedEarly("It ended without saying it finished.".into())
    }

    #[test]
    fn lost_says_less_than_a_failure_a_pull_request_or_a_stop() {
        let lost = Facts {
            lost: true,
            boss: "web",
            ..task()
        };
        assert!(matches!(derive(&lost), State::Lost { .. }));
        let open = pr(|_| {});
        let with_pr = Facts {
            pr: Some(&open),
            ..lost
        };
        assert!(matches!(derive(&with_pr), State::Done { ready: true }));
        let with_error = Facts {
            error: Some("boom"),
            ..lost
        };
        assert!(matches!(derive(&with_error), State::Failed(_)));
        let done = Facts {
            done: true,
            done_at: 0,
            ..lost
        };
        assert!(matches!(derive(&done), State::Done { .. }));
        let stopped = Facts {
            stopped_by_user: true,
            ..lost
        };
        assert_eq!(derive(&stopped), State::StoppedByUser);
    }

    #[test]
    fn every_state_follows_from_the_facts() {
        let open = pr(|_| {});
        let checking = pr(|p| p.checks_passed = 1);
        let review = pr(|p| p.review = "REVIEW_REQUIRED".into());
        let broken = pr(|p| p.checks_failed = 1);
        let changes = pr(|p| p.review = "CHANGES_REQUESTED".into());
        let conflict = pr(|p| p.mergeable = "CONFLICTING".into());
        let closed = pr(|p| p.state = "CLOSED".into());
        let ask = "May I delete the old files?";
        let asked = State::NeedsAnswer {
            question: ask.into(),
            yes_no: true,
        };

        let table: Vec<(&str, Facts, State)> = vec![
            (
                "running",
                Facts {
                    running: true,
                    step: "Editing a.rs",
                    last_activity: NOW - 5,
                    ..task()
                },
                working("Editing a.rs", Some(5)),
            ),
            (
                "waiting for a slot",
                Facts {
                    queued: true,
                    ..task()
                },
                working("Waiting to start", None),
            ),
            (
                "new worker",
                Facts {
                    setting_up: true,
                    queued: true,
                    ..task()
                },
                working("Setting up", None),
            ),
            (
                "review",
                Facts {
                    pr: Some(&review),
                    ..task()
                },
                State::WaitingForReview,
            ),
            (
                "checks",
                Facts {
                    pr: Some(&checking),
                    ..task()
                },
                State::ChecksRunning {
                    passed: 1,
                    total: 3,
                },
            ),
            (
                "paused",
                Facts {
                    paused_until: NOW + 60,
                    queued: true,
                    ..task()
                },
                State::Paused { until: NOW + 60 },
            ),
            (
                "pause over",
                Facts {
                    paused_until: NOW - 1,
                    queued: true,
                    ..task()
                },
                working("Waiting to start", None),
            ),
            (
                "gave up on the limit",
                Facts {
                    paused_until: u64::MAX,
                    ..task()
                },
                failed("It is still over the usage limit after many tries."),
            ),
            (
                "failed turn",
                Facts {
                    error: Some("No network.\nmore"),
                    ..task()
                },
                failed("No network."),
            ),
            (
                "failed check",
                Facts {
                    pr: Some(&broken),
                    ..task()
                },
                failed("A check failed on the pull request."),
            ),
            (
                "changes",
                Facts {
                    pr: Some(&changes),
                    ..task()
                },
                failed("The reviewer asked for changes."),
            ),
            (
                "conflict",
                Facts {
                    pr: Some(&conflict),
                    ..task()
                },
                failed("The pull request has a merge conflict."),
            ),
            (
                "closed pull request",
                Facts {
                    pr: Some(&closed),
                    ..task()
                },
                failed("The pull request was closed without merging."),
            ),
            (
                "real question",
                Facts {
                    question: Some(ask),
                    ..task()
                },
                asked.clone(),
            ),
            // Rule 1: a failed or limit-stopped turn never asks.
            (
                "failed with a question",
                Facts {
                    question: Some(ask),
                    error: Some("Boom"),
                    ..task()
                },
                failed("Boom"),
            ),
            (
                "paused with a question",
                Facts {
                    question: Some(ask),
                    paused_until: NOW + 60,
                    ..task()
                },
                State::Paused { until: NOW + 60 },
            ),
            // Rule 3: done without a pull request is done.
            (
                "just done",
                Facts {
                    done: true,
                    done_at: NOW - 1,
                    ..task()
                },
                working("Looking for the pull request", None),
            ),
            (
                "done, no pull request",
                Facts {
                    done: true,
                    done_at: NOW - PR_GRACE,
                    ..task()
                },
                State::Done { ready: false },
            ),
            (
                "mergeable",
                Facts {
                    pr: Some(&open),
                    ..task()
                },
                State::Done { ready: true },
            ),
            (
                "reported",
                Facts {
                    reported: true,
                    boss: "lead:web",
                    last_activity: NOW - 9,
                    ..task()
                },
                State::WaitingFor {
                    name: "lead:web".into(),
                    since: NOW - 9,
                },
            ),
            ("no done, no report", task(), stopped()),
            (
                "stopped by the user",
                Facts {
                    stopped_by_user: true,
                    ..task()
                },
                State::StoppedByUser,
            ),
            (
                "Stop wins over a question, a failure and a pause",
                Facts {
                    stopped_by_user: true,
                    question: Some(ask),
                    error: Some("Boom"),
                    paused_until: NOW + 60,
                    ..task()
                },
                State::StoppedByUser,
            ),
            (
                "lead that reported",
                Facts {
                    reported: true,
                    boss: "the orchestrator",
                    now: NOW,
                    ..Facts::default()
                },
                State::WaitingFor {
                    name: "the orchestrator".into(),
                    since: 0,
                },
            ),
            (
                "lead with nothing to do",
                Facts {
                    now: NOW,
                    ..Facts::default()
                },
                State::Idle,
            ),
            // Rule 4: a removed folder closes, whatever else is true.
            (
                "folder gone",
                Facts {
                    folder_gone: true,
                    running: true,
                    question: Some(ask),
                    error: Some("directory name is invalid"),
                    ..task()
                },
                State::Closed,
            ),
        ];
        for (name, facts, wanted) in table {
            assert_eq!(derive(&facts), wanted, "{name}");
        }
    }

    // Rule 2: Allow and Deny only for yes/no questions.
    #[test]
    fn only_yes_no_questions_get_allow_and_deny() {
        for yes in [
            "May I delete the old files?",
            "Two layouts fit. Can I use the wide one?",
            "Is it fine to push?",
        ] {
            assert!(is_yes_no(yes), "{yes}");
        }
        for no in [
            "Which layout do you want?",
            "Should I use the wide one or the narrow one?",
            "Please send me the key.",
            "What is the password?",
        ] {
            assert!(!is_yes_no(no), "{no}");
        }
    }

    #[test]
    fn the_status_line_counts_what_matters() {
        assert_eq!(summary(&[State::Idle]), "Nothing needs you");
        let states = [
            working("x", None),
            State::WaitingForReview,
            State::ChecksRunning {
                passed: 0,
                total: 1,
            },
            State::Paused { until: 1 },
            failed("x"),
        ];
        assert_eq!(
            summary(&states),
            "1 working · 2 waiting for review · 2 with a problem · nothing needs you"
        );
        assert_eq!(
            summary_parts(&states)
                .into_iter()
                .map(|(_, alert)| alert)
                .collect::<Vec<_>>(),
            [None, None, Some(Attention::Problem), None]
        );
        assert_eq!(
            State::Paused { until: 3600 + 300 }.text(3600),
            "Problem: usage limit, retrying at 02:05"
        );
    }

    /// A real folder to stand for the repo, so it counts as reachable.
    fn board() -> (Project, u64) {
        let mut project = crate::demo::state().projects.remove(0);
        project.repos[0].path = std::env::temp_dir();
        let card = &mut project.cards[0];
        card.repo = 0;
        card.pr = None;
        card.done = false;
        card.worktree = std::env::temp_dir().join("sugento-no-such-folder");
        let (id, worker) = (card.id, card.worker);
        let agent = project.agent_mut(worker).unwrap();
        agent.busy = false;
        agent.push(Who::Agent, "I read the code.");
        (project, id)
    }

    fn card(project: &Project, id: u64) -> &Card {
        project.cards.iter().find(|c| c.id == id).unwrap()
    }

    /// One check of all folders at time `at`.
    fn check(project: &mut Project, missing: &mut HashMap<PathBuf, u64>, at: u64) {
        let seen = folders(project)
            .into_iter()
            .map(|(worktree, repo)| {
                let found = look(&worktree, &repo);
                (worktree, found)
            })
            .collect();
        check_folders(project, &seen, missing, at);
    }

    /// Checks twice, far enough apart to close.
    fn check_twice(project: &mut Project) -> HashMap<PathBuf, u64> {
        let mut missing = HashMap::new();
        check(project, &mut missing, NOW);
        check(project, &mut missing, NOW + GONE_AFTER);
        missing
    }

    #[test]
    fn a_card_closes_only_after_two_checks_minutes_apart() {
        let (mut project, id) = board();
        let mut missing = HashMap::new();
        for at in [NOW, NOW + 1, NOW + GONE_AFTER - 1] {
            check(&mut project, &mut missing, at);
            assert!(!card(&project, id).closed);
        }
        check(&mut project, &mut missing, NOW + GONE_AFTER);
        assert!(card(&project, id).closed);

        project.refresh_cards();
        let closed = card(&project, id);
        assert!(!closed.needs_user);
        assert_eq!(closed.kind, Kind::Shipped);
        assert_eq!(closed.label, crate::words::CLOSED);
        let lead = project.lead_of(0).unwrap();
        let title = &closed.title;
        let note =
            format!("[from system] The task \"{title}\" was closed: its folder was removed.");
        assert!(lead.notes.contains(&note));
        let shown = format!("The task \"{title}\" ended: its work folder was deleted.");
        assert!(lead.transcript.iter().any(|entry| entry.text == shown));
        // The worker and its chat stay.
        let agent = project.agent(closed.worker).unwrap();
        assert!(
            agent
                .transcript
                .iter()
                .any(|e| e.text == "I read the code.")
        );
        // Its task is not counted as merged.
        assert!(!project.queue.iter().any(|i| i.card == Some(id) && i.merged));
    }

    #[test]
    fn a_kept_worker_whose_folder_is_gone_closes() {
        let (mut project, id) = board();
        let worker = card(&project, id).worker;
        let merged = pr(|p| p.state = "MERGED".into());
        project.cards.iter_mut().find(|c| c.id == id).unwrap().pr = Some(merged);
        let kept = "PR #1 merged; its folder could not be checked";
        project.agent_mut(worker).unwrap().kept = kept.into();
        let cancelled = |p: &Project| p.queue.iter().filter(|i| i.cancelled).count();
        let before = cancelled(&project);

        check_twice(&mut project);
        project.refresh_cards();
        let closed = card(&project, id);
        assert!(closed.closed);
        assert_eq!(closed.label, crate::words::CLOSED);
        assert!(project.agent(worker).is_some());
        assert_eq!(cancelled(&project), before);
    }

    #[test]
    fn a_running_worker_is_not_closed() {
        let (mut project, id) = board();
        let worker = card(&project, id).worker;
        project.agent_mut(worker).unwrap().busy = true;
        check_twice(&mut project);
        assert!(!card(&project, id).closed);
        project.agent_mut(worker).unwrap().busy = false;
        check_twice(&mut project);
        assert!(card(&project, id).closed);
    }

    #[test]
    fn an_unreachable_repo_closes_nothing() {
        let (mut project, id) = board();
        let mut missing = HashMap::new();
        check(&mut project, &mut missing, NOW);
        project.repos[0].path = std::env::temp_dir().join("sugento-unplugged");
        check(&mut project, &mut missing, NOW + GONE_AFTER);
        assert!(!card(&project, id).closed);
        // The drive is back: the count starts again.
        project.repos[0].path = std::env::temp_dir();
        check(&mut project, &mut missing, NOW + GONE_AFTER + 1);
        assert!(!card(&project, id).closed);
    }

    #[test]
    fn a_finished_card_is_left_alone() {
        let finished: [fn(&mut Card); 3] = [
            |c| c.done = true,
            |c| c.merged = true,
            |c| c.pr = Some(pr(|_| {})),
        ];
        for finish in finished {
            let (mut project, id) = board();
            finish(&mut project.cards[0]);
            check_twice(&mut project);
            assert!(!card(&project, id).closed);
        }
    }

    #[test]
    fn a_closed_card_opens_again_when_its_folder_is_back() {
        let (mut project, id) = board();
        let issue = card(&project, id).issue.unwrap();
        crate::queue::started(&mut project, 0, issue, id);
        let mut missing = check_twice(&mut project);
        assert!(card(&project, id).closed);

        let folder = card(&project, id).worktree.clone();
        let seen = HashMap::from([(folder, Seen::There)]);
        check_folders(&mut project, &seen, &mut missing, NOW + 999);
        let open = card(&project, id);
        assert!(!open.closed && !open.merged);
        assert!(
            !project
                .queue
                .iter()
                .any(|i| i.issue == issue && i.cancelled)
        );
    }

    // A state file of an older version, whose folders are all gone.
    #[test]
    fn no_chat_is_lost_when_old_cards_point_at_missing_folders() {
        let mut state: crate::model::State =
            serde_json::from_str(include_str!("testdata/state-0.10.13.json")).unwrap();
        let mut closed = 0;
        for project in &mut state.projects {
            for repo in &mut project.repos {
                repo.path = std::env::temp_dir();
            }
            let chats = |project: &Project| -> Vec<(u64, Vec<String>)> {
                project
                    .agents
                    .iter()
                    .map(|a| {
                        let said = a.transcript.iter().map(|e| e.text.clone()).collect();
                        (a.id, said)
                    })
                    .collect()
            };
            let before = chats(project);
            let cards = project.cards.len();
            // Its finished card is left alone.
            check_twice(project);
            assert!(!project.cards.iter().any(|c| c.closed));
            // The same card, had it not been finished.
            for card in &mut project.cards {
                card.done = false;
                card.pr = None;
            }
            check_twice(project);
            project.refresh_cards();
            closed += project.cards.iter().filter(|c| c.closed).count();
            assert_eq!(project.cards.len(), cards);
            // Only the leads got a new line about the closed cards.
            for ((id, said), (after_id, after)) in before.iter().zip(chats(project)) {
                assert_eq!(*id, after_id);
                assert!(after.starts_with(said));
            }
            assert_eq!(project.agents.len(), before.len());
        }
        assert!(closed > 0, "the file must have cards that close");
    }

    // A state saved by an older version: the worker sent its report, and a
    // later message made the app forget that.
    #[test]
    fn an_old_state_with_a_sent_report_loads_as_done() {
        let load = |failed_after: bool, stopped: bool| {
            let mut saved: serde_json::Value =
                serde_json::from_str(include_str!("testdata/state-0.10.13.json")).unwrap();
            let project = &mut saved["projects"][0];
            project["cards"][0]["done"] = false.into();
            // Long enough ago that no pull request is still looked for.
            project["cards"][0]["updated"] = 0.into();
            project["cards"][0]["pr"] = serde_json::Value::Null;
            let worker = project["cards"][0]["worker"].clone();
            let agents = project["agents"].as_array_mut().unwrap();
            let name = agents.iter().find(|a| a["id"] == worker).unwrap()["name"].clone();
            let lead = agents
                .iter_mut()
                .find(|a| a["role"].to_string().contains("Lead"))
                .unwrap();
            lead["transcript"].as_array_mut().unwrap().push(
                serde_json::json!({ "who": { "From": name }, "text": "All done.", "at": 100 }),
            );
            if stopped {
                let agent = agents.iter_mut().find(|a| a["id"] == worker).unwrap();
                agent["stopped_by_user"] = true.into();
            }
            if failed_after {
                let agent = agents.iter_mut().find(|a| a["id"] == worker).unwrap();
                agent["transcript"]
                    .as_array_mut()
                    .unwrap()
                    .push(serde_json::json!(
                        { "who": "System", "text": "The turn failed: no folder", "at": 200 }
                    ));
            }
            let mut state: crate::model::State = serde_json::from_value(saved).unwrap();
            let mut project = state.projects.remove(0);
            assert_eq!(project.cards[0].finished, None);
            mark_finished(&mut project);
            project.refresh_cards();
            project
        };
        let done = load(false, false);
        assert_eq!(of_card(&done, &done.cards[0]), State::Done { ready: false });
        assert_eq!(done.cards[0].kind, Kind::Ready);
        // It stays done: moving there does not start the wait again.
        let mut again = done.clone();
        again.refresh_cards();
        assert_eq!(again.cards[0].kind, Kind::Ready);
        // Judged once only, and a failure after the report does not count.
        let failed = load(true, false);
        assert_eq!(failed.cards[0].finished, Some(false));
        // The user stopped it after it had messaged the lead: not finished.
        let stopped = load(false, true);
        assert_eq!(stopped.cards[0].finished, Some(false));
        assert_eq!(of_card(&stopped, &stopped.cards[0]), State::StoppedByUser);
    }

    // Rule 1: older versions flagged a failed turn as "needs your answer".
    #[test]
    fn a_stale_needs_you_flag_is_dropped() {
        let mut project = crate::demo::state().projects.remove(0);
        let worker = project.cards[2].worker;
        let agent = project.agent_mut(worker).unwrap();
        agent.busy = false;
        agent.needs_user = true;
        agent.push(Who::System, "The turn failed: directory name is invalid");
        project.cards[2].needs_user = true;

        project.refresh_cards();
        assert!(!project.agent(worker).unwrap().needs_user);
        assert!(!project.cards[2].needs_user);
        assert_eq!(project.cards[2].label, "Problem: directory name is invalid");
    }

    #[test]
    fn the_three_cases_read_differently_and_only_a_question_is_needs_you() {
        let cases = [
            (
                State::NeedsAnswer {
                    question: "Which one?".into(),
                    yes_no: false,
                },
                Attention::NeedsYou,
                "Needs you",
            ),
            (
                State::WaitingFor {
                    name: "lead:web".into(),
                    since: 3600 + 300,
                },
                Attention::Waiting,
                "Waiting for lead:web since 01:05",
            ),
            (
                failed("No network."),
                Attention::Problem,
                "Problem: No network.",
            ),
        ];
        for (state, attention, text) in cases {
            assert_eq!(state.attention(), Some(attention));
            assert_eq!(state.text(0), text);
            assert_eq!(state.needs_you(), attention == Attention::NeedsYou);
        }
    }

    fn open_card(project: &mut Project) -> usize {
        for agent in &mut project.agents {
            agent.needs_user = false;
            agent.error.clear();
            agent.stopped_by_user = false;
            agent.resume = Default::default();
            agent.kept.clear();
        }
        let index = project.cards.iter().position(|c| !c.merged).unwrap();
        let card = &mut project.cards[index];
        card.done = false;
        card.finished = Some(false);
        card.marks.ended = None;
        card.marks.placed = None;
        index
    }

    #[test]
    fn the_app_review_and_findings_keep_an_idle_card_out_of_ready() {
        use crate::review::Verdict;
        let mut project = crate::demo::state().projects.remove(0);
        let index = open_card(&mut project);
        let worker = project.cards[index].worker;
        let agent = project.agent_mut(worker).unwrap();
        agent.busy = false;
        agent.ready = true;
        agent.inbox.clear();
        let card = &mut project.cards[index];
        card.pr = Some(pr(|_| {}));
        card.review.pr = 1;
        card.review.running = true;
        project.refresh_cards();
        assert_eq!(project.cards[index].kind, Kind::InReview);
        project.cards[index].review.running = false;
        project.cards[index].review.verdict = Verdict::Findings;
        project.refresh_cards();
        assert_eq!(project.cards[index].kind, Kind::Working);
        project.cards[index].review = Default::default();
        project.cards[index].pr = Some(pr(|p| {
            p.checks_total = 0;
            p.checks_passed = 0;
        }));
        project.refresh_cards();
        assert_eq!(project.cards[index].kind, Kind::InReview);
        project.cards[index].review.pr = 1;
        project.cards[index].review.verdict = Verdict::Clean;
        project.refresh_cards();
        assert_eq!(project.cards[index].kind, Kind::Ready);
    }

    // #369: a problem an agent can fix stays in its working or review column,
    // and the header agrees with the columns.
    #[test]
    fn a_fixable_problem_is_not_a_decision_for_the_user() {
        let mut project = crate::demo::state().projects.remove(0);
        let index = open_card(&mut project);
        project.cards[index].pr = Some(PrInfo {
            number: 7,
            state: "OPEN".into(),
            mergeable: "CONFLICTING".into(),
            ..PrInfo::default()
        });
        project.refresh_cards();
        let card = &project.cards[index];
        assert_ne!(card.kind, Kind::NeedsYou);
        assert!(card.label.contains("merge conflict"));
        let header = summary(&of_project(&project));
        assert!(header.contains("with a problem"), "{header}");
        assert!(
            !project.cards.iter().any(|c| c.kind == Kind::NeedsYou),
            "{header}"
        );
        assert!(header.ends_with("nothing needs you"), "{header}");
        // A closed pull request is the same.
        project.cards[index].pr.as_mut().unwrap().state = "CLOSED".into();
        project.refresh_cards();
        assert_ne!(project.cards[index].kind, Kind::NeedsYou);
    }

    #[test]
    fn a_real_question_and_the_header_agree() {
        let mut project = crate::demo::state().projects.remove(0);
        let index = open_card(&mut project);
        project.cards[index].pr = None;
        let id = project.cards[index].worker;
        let agent = project.agent_mut(id).unwrap();
        agent.needs_user = true;
        crate::question::ask(agent, id, "Which one?", Vec::new());
        project.refresh_cards();
        assert_eq!(project.cards[index].kind, Kind::NeedsYou);
        let in_column = project
            .cards
            .iter()
            .filter(|c| !c.is_over() && c.kind == Kind::NeedsYou)
            .count();
        assert!(in_column >= 1);
        assert!(needs_you_count(&project, None) >= in_column);
        assert!(!summary(&of_project(&project)).contains("nothing needs you"));
    }

    // #369: a merged card ships at once, though its worker is kept.
    #[test]
    fn a_merged_card_ships_even_when_its_worker_is_kept() {
        let mut project = crate::demo::state().projects.remove(0);
        let index = open_card(&mut project);
        project.cards[index].pr = Some(PrInfo {
            number: 342,
            state: "MERGED".into(),
            ..PrInfo::default()
        });
        let id = project.cards[index].worker;
        project.agent_mut(id).unwrap().kept =
            "PR #342 merged; its team lead just sent it more".into();
        project.refresh_cards();
        let card = &project.cards[index];
        assert_eq!(card.kind, Kind::Shipped);
        assert!(
            card.label.contains("team lead just sent it more"),
            "{}",
            card.label
        );
    }

    #[test]
    fn needs_you_is_one_number() {
        let mut project = crate::demo::state().projects.remove(0);
        for agent in &mut project.agents {
            agent.needs_user = false;
            agent.error.clear();
        }
        let asking: Vec<_> = [
            project.chief().unwrap().id,
            project.lead_of(0).unwrap().id,
            project
                .cards
                .iter()
                .find(|c| c.repo == 0 && !c.merged)
                .unwrap()
                .worker,
        ]
        .into();
        for id in asking {
            let agent = project.agent_mut(id).unwrap();
            agent.needs_user = true;
            agent.stopped_by_user = false;
            agent.resume = Default::default();
            crate::question::ask(agent, id, "Which one?", Vec::new());
        }
        project.refresh_cards();
        let all = needs_you_count(&project, None);
        let repos: usize = (0..project.repos.len())
            .map(|repo| needs_you_count(&project, Some(repo)))
            .sum();
        assert_eq!((all, repos), (3, 2));
        assert!(summary(&of_project(&project)).ends_with("3 need you"));
    }

    // An old card flagged `needs_user` is one of the three, by what is known.
    #[test]
    fn an_old_needs_user_card_is_sorted_by_what_is_known() {
        let load = |change: &dyn Fn(&mut Agent)| {
            let mut project = crate::demo::state().projects.remove(0);
            let card = &mut project.cards[2];
            card.pr = None;
            card.done = false;
            card.finished = Some(false);
            card.needs_user = true;
            let worker = card.worker;
            let agent = project.agent_mut(worker).unwrap();
            agent.busy = false;
            agent.inbox.clear();
            agent.transcript.clear();
            agent.error.clear();
            agent.reported = false;
            agent.stopped_by_user = false;
            agent.resume = Default::default();
            agent.needs_user = true;
            change(agent);
            project.refresh_cards();
            of_card(&project, &project.cards[2]).attention()
        };
        let asked = load(&|a| a.push(Who::Agent, "Needs you: May I?"));
        assert_eq!(asked, Some(Attention::NeedsYou));
        let failed = load(&|a| a.push(Who::System, "The turn failed: no folder"));
        assert_eq!(failed, Some(Attention::Problem));
        let limit = load(&|a| a.resume.paused_until = u64::MAX);
        assert_eq!(limit, Some(Attention::Problem));
        let reported = load(&|a| a.reported = true);
        assert_eq!(reported, Some(Attention::Waiting));
        assert_eq!(load(&|_| {}), Some(Attention::Problem));
    }
}
