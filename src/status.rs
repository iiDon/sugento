//! The one true state of an agent and its card, in plain words.
//!
//! `derive` is pure: it only looks at the facts it is given. The rest of this
//! file collects those facts from a project.

use std::path::Path;

use crate::model::{Agent, AgentId, Card, Column, PrInfo, Project, Role, Who, now};

/// A finished worker's pull request is looked for this long before the task
/// counts as done without one.
const PR_GRACE: u64 = 60;

/// Everything the state depends on.
#[derive(Clone, Copy, Default, Debug)]
pub struct Facts<'a> {
    /// The card's folder was removed.
    pub folder_gone: bool,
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
    /// The last turn ended with a report to the lead.
    pub reported: bool,
    /// The user stopped the last turn.
    pub stopped_by_user: bool,
    pub now: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Its folder was removed.
    Closed,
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
    /// Told the lead something and waits for it.
    WaitingForLead,
    /// Finished. `ready` means its pull request can be merged.
    Done {
        ready: bool,
    },
    /// An orchestrator or lead with nothing to do.
    Idle,
}

pub fn derive(facts: &Facts) -> State {
    if facts.folder_gone {
        return State::Closed;
    }
    // A failed or paused turn never asks for an answer.
    let paused = facts.paused_until > facts.now;
    if facts.error.is_none()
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
    if let Some(error) = facts.error {
        return State::Failed(plain(error));
    }
    if facts.setting_up {
        return waiting("Setting up");
    }
    if facts.queued {
        return waiting("Waiting to start");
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
    if !facts.task {
        return State::Idle;
    }
    if facts.reported {
        return State::WaitingForLead;
    }
    State::StoppedEarly(
        if facts.stopped_by_user {
            "You stopped it before it finished."
        } else {
            "It ended without saying it finished."
        }
        .to_owned(),
    )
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

impl State {
    /// Does the user have to act?
    pub fn needs_you(&self) -> bool {
        matches!(
            self,
            State::NeedsAnswer { .. } | State::Failed(_) | State::StoppedEarly(_)
        )
    }

    /// The column of a card in this state.
    pub fn column(&self) -> Column {
        match self {
            State::Closed => Column::Shipped,
            State::NeedsAnswer { .. } | State::Failed(_) | State::StoppedEarly(_) => {
                Column::NeedsYou
            }
            State::WaitingForReview | State::ChecksRunning { .. } => Column::InReview,
            State::Working { step, .. } if step == "Looking for the pull request" => {
                Column::InReview
            }
            State::Done { .. } => Column::Ready,
            _ => Column::Working,
        }
    }

    /// Like `text`, with the time where a narrow card does not cut it off.
    pub fn card_text(&self, offset: i64) -> String {
        match self {
            State::Working {
                step,
                quiet: Some(secs),
            } => format!("{} ago · {step}", span(*secs)),
            State::Paused { until } => format!("Resumes at {}", clock(*until, offset)),
            other => other.text(offset),
        }
    }

    /// The short text for a card or an agent. `offset` is the local time
    /// zone in seconds.
    pub fn text(&self, offset: i64) -> String {
        match self {
            State::Closed => "Closed: its folder was removed".to_owned(),
            State::Working { step, quiet: None } => step.clone(),
            State::Working {
                step,
                quiet: Some(secs),
            } => format!("{step} · last activity {} ago", span(*secs)),
            State::WaitingForReview => "Waiting for review".to_owned(),
            State::ChecksRunning { passed, total } => {
                format!("Checks running: {passed} of {total} passed")
            }
            State::Paused { until } => {
                format!("Paused: continues by itself at {}", clock(*until, offset))
            }
            State::Failed(why) => format!("Failed: {why}"),
            State::NeedsAnswer { .. } => "Needs your answer".to_owned(),
            State::StoppedEarly(why) => format!("Stopped early: {why}"),
            State::WaitingForLead => "Waiting for the team lead".to_owned(),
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

/// The one status line at the top of a project.
pub fn summary(states: &[State]) -> String {
    let count = |wanted: fn(&State) -> bool| states.iter().filter(|s| wanted(s)).count();
    let parts = [
        (count(|s| matches!(s, State::Working { .. })), "working"),
        (
            count(|s| matches!(s, State::WaitingForReview | State::ChecksRunning { .. })),
            "waiting for review",
        ),
        (count(|s| matches!(s, State::Paused { .. })), "paused"),
        (count(State::needs_you), "need you"),
    ];
    let mut line: Vec<String> = parts
        .iter()
        .filter(|(many, _)| *many > 0)
        .map(|(many, what)| format!("{many} {what}"))
        .collect();
    if parts[3].0 == 0 {
        line.push("nothing needs you".to_owned());
    }
    line.join(" · ")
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

fn agent_facts(agent: &Agent) -> Facts<'_> {
    Facts {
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
        now: now(),
        ..Facts::default()
    }
}

fn card_facts<'a>(card: &'a Card, worker: Option<&'a Agent>) -> Facts<'a> {
    let mut facts = worker.map(agent_facts).unwrap_or_else(|| Facts {
        now: now(),
        ..Facts::default()
    });
    facts.folder_gone = card.closed;
    facts.setting_up = worker.is_some_and(|a| !a.ready);
    facts.task = true;
    facts.pr = card.pr.as_ref();
    facts.done = card.done;
    facts.done_at = card.updated;
    facts
}

pub fn of_card(project: &Project, card: &Card) -> State {
    derive(&card_facts(card, project.agent(card.worker)))
}

/// A worker's state is its card's state.
pub fn of_agent(project: &Project, agent: &Agent) -> State {
    if let Role::Worker { card, .. } = agent.role
        && let Some(card) = project.cards.iter().find(|c| c.id == card)
    {
        return of_card(project, card);
    }
    derive(&agent_facts(agent))
}

/// The states shown in the status line: every open card, and the
/// orchestrator and leads that are doing or asking something.
pub fn of_project(project: &Project) -> Vec<State> {
    let cards = project
        .cards
        .iter()
        .filter(|c| !c.merged)
        .map(|c| of_card(project, c));
    let bosses = project
        .agents
        .iter()
        .filter(|a| !matches!(a.role, Role::Worker { .. }))
        .map(|a| derive(&agent_facts(a)));
    cards.chain(bosses).collect()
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

/// Closes every card whose folder was removed and lets its worker go, so no
/// turn is ever started there. Returns the workers that went.
pub fn close_gone(project: &mut Project) -> Vec<AgentId> {
    let mut gone = Vec::new();
    for card in &mut project.cards {
        if card.merged || card.worktree.as_os_str().is_empty() {
            continue;
        }
        // A folder that is still being made is not "removed". A repo that is
        // not reachable (say, a disconnected drive) says nothing either.
        let made = project
            .agents
            .iter()
            .any(|a| a.id == card.worker && a.ready);
        let repo = project.repos.get(card.repo);
        if !made || card.worktree.is_dir() || !repo.is_some_and(|r| Path::is_dir(&r.path)) {
            continue;
        }
        card.closed = true;
        // A closed card rests with the merged ones.
        card.merged = true;
        card.needs_user = false;
        card.updated = now();
        gone.push((card.worker, card.id, card.repo, card.title.clone()));
    }
    for (_, card, repo, title) in &gone {
        // Like a removed card: its queued task is not started again.
        crate::queue::cancel(project, *card);
        if let Some(lead) = project.lead_of(*repo).map(|a| a.id) {
            let text = format!("The task \"{title}\" was closed: its folder was removed.");
            if let Some(lead) = project.agent_mut(lead) {
                lead.notes.push(format!("[from system] {text}"));
                lead.push(Who::System, text);
            }
        }
    }
    let workers: Vec<AgentId> = gone.into_iter().map(|(worker, ..)| worker).collect();
    project.agents.retain(|a| !workers.contains(&a.id));
    workers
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
                    ..task()
                },
                State::WaitingForLead,
            ),
            ("no done, no report", task(), stopped()),
            (
                "stopped by the user",
                Facts {
                    stopped_by_user: true,
                    ..task()
                },
                State::StoppedEarly("You stopped it before it finished.".into()),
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
        assert_eq!(summary(&[State::Idle]), "nothing needs you");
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
            "1 working · 2 waiting for review · 1 paused · 1 need you"
        );
        assert_eq!(
            State::Paused { until: 3600 + 300 }.text(3600),
            "Paused: continues by itself at 02:05"
        );
    }

    // Rule 4, and the real case of #63: the folders of workers were removed.
    #[test]
    fn a_card_whose_folder_is_gone_closes_itself() {
        let repo = std::env::temp_dir();
        let mut project = crate::demo::state().projects.remove(0);
        project.repos[0].path = repo.clone();
        let card = &project.cards[0];
        let (id, worker) = (card.id, card.worker);
        project.cards[0].worktree = repo.join("sugento-no-such-folder");
        project.cards[0].needs_user = true;

        assert_eq!(close_gone(&mut project), [worker]);
        // No worker is left to start a turn in the missing folder.
        assert!(project.agent(worker).is_none());
        project.refresh_cards();
        let card = project.cards.iter().find(|c| c.id == id).unwrap();
        assert!(!card.needs_user);
        assert_eq!(card.column, Column::Shipped);
        assert_eq!(card.label, "Closed: its folder was removed");
        // Its task is not counted as merged.
        assert!(!project.queue.iter().any(|i| i.card == Some(id) && i.merged));
        assert!(close_gone(&mut project).is_empty());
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
        assert_eq!(project.cards[2].label, "Failed: directory name is invalid");
    }
}
