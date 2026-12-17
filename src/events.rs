//! The app itself tells the repo's lead and the orchestrator what happened,
//! so no agent has to poll.

use crate::model::{AgentId, Kind, PrInfo, Project};

/// How long a worker that did not say "done" is left alone before it counts
/// as finished without a PR. A poll that started before it opened one may
/// still be on its way.
const SETTLE: u64 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    PrMerged {
        number: u64,
    },
    /// The checks still fail and the worker has no fix tries left.
    ChecksFailed {
        number: u64,
        tries: u32,
    },
    NoPr {
        worker: String,
    },
    /// A queued task that can never start as things are.
    Blocked {
        issue: u64,
        reason: String,
    },
    /// A queued task that was not started yet, and is tried again by itself.
    Waits {
        issue: u64,
        reason: String,
    },
    Paused {
        worker: String,
    },
    Resumed {
        worker: String,
    },
}

impl Event {
    pub fn message(&self) -> String {
        match self {
            Event::PrMerged { number } => format!("PR #{number} merged, slot free"),
            Event::ChecksFailed { number, tries } => {
                format!("PR #{number}: checks still fail after {tries} fix tries")
            }
            Event::NoPr { worker } => format!("{worker} ended its turn without a PR"),
            Event::Blocked { issue, reason } => format!(
                "Queued task #{issue} is blocked: {reason}. Queue it again to change what it comes after."
            ),
            Event::Waits { issue, reason } => {
                format!("Queued task #{issue} was not started: {reason}.")
            }
            Event::Paused { worker } => format!("{worker} is paused by a usage limit"),
            Event::Resumed { worker } => format!("{worker} resumed after a usage limit"),
        }
    }

    /// The event after which this one is news again.
    fn opposite(&self) -> Option<Event> {
        match self {
            Event::Paused { worker } => Some(Event::Resumed {
                worker: worker.clone(),
            }),
            Event::Resumed { worker } => Some(Event::Paused {
                worker: worker.clone(),
            }),
            _ => None,
        }
    }
}

/// Who hears about events of a repo: its lead and the orchestrator.
pub fn receivers(project: &Project, repo: usize) -> Vec<AgentId> {
    [project.lead_of(repo), project.chief()]
        .into_iter()
        .flatten()
        .map(|a| a.id)
        .collect()
}

/// Delivers an event with no card to the repo's lead only. The caller sees
/// to it that it is told once.
pub fn tell_lead(project: &mut Project, repo: usize, event: &Event) {
    if let Some(id) = project.lead_of(repo).map(|a| a.id) {
        project.deliver(id, "system", &event.message());
    }
}

/// Delivers a card's event, unless it was already told.
pub fn tell(project: &mut Project, card_id: u64, event: &Event) {
    let Some(card) = project.cards.iter_mut().find(|c| c.id == card_id) else {
        return;
    };
    let text = event.message();
    if card.told.contains(&text) {
        return;
    }
    if let Some(opposite) = event.opposite() {
        let old = opposite.message();
        card.told.retain(|told| *told != old);
    }
    card.told.push(text.clone());
    let repo = card.repo;
    for id in receivers(project, repo) {
        project.deliver(id, "system", &text);
    }
}

/// What a GitHub answer says happened to the repo's cards.
fn found(project: &Project, repo: usize, prs: &[PrInfo], now: u64) -> Vec<(u64, Event)> {
    let mut events = Vec::new();
    for card in project
        .cards
        .iter()
        .filter(|c| c.repo == repo && !c.is_over())
    {
        let Some(worker) = project.agent(card.worker) else {
            continue;
        };
        let idle = worker.ready && !worker.busy && worker.inbox.is_empty();
        let newest = prs
            .iter()
            .filter(|pr| pr.branch == card.branch)
            .max_by_key(|pr| (pr.state == "OPEN", pr.number));
        let event = match newest {
            Some(pr) if pr.state == "MERGED" => Event::PrMerged { number: pr.number },
            Some(pr)
                if pr.state == "OPEN"
                    && pr.checks_failed > 0
                    && idle
                    && card.fix_attempts >= project.max_fix =>
            {
                Event::ChecksFailed {
                    number: pr.number,
                    tries: card.fix_attempts,
                }
            }
            // The board already gave up waiting for a pull request.
            None if idle
                && card.pr.is_none()
                && !card.needs_user
                && worker.error.is_empty()
                // Not paused, and not stopped by the user, who knows.
                && crate::resume::may_start(worker)
                // One finished by its report alone: the lead has that report.
                && (card.done || !card.is_finished())
                && (crate::status::stalled(project, card)
                    || card.done && card.kind == Kind::Ready)
                && (card.done || now >= card.updated.max(worker.turn_ended) + SETTLE) =>
            {
                Event::NoPr {
                    worker: worker.name.clone(),
                }
            }
            _ => continue,
        };
        events.push((card.id, event));
    }
    events
}

/// Tells what a GitHub answer shows. Call it after the workers were asked to
/// fix their pull requests, and before merged cards are shipped.
pub fn after_poll(project: &mut Project, repo: usize, prs: &[PrInfo], now: u64) {
    for (card, event) in found(project, repo, prs, now) {
        tell(project, card, &event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Agent, Card, ModelSpec, Role};

    const CHIEF: AgentId = 1;
    const LEAD: AgentId = 2;
    const WORKER: AgentId = 3;
    const CARD: u64 = 7;

    /// One repo with a lead, and an idle worker with a card.
    fn project() -> Project {
        let spec = ModelSpec::parse("claude:haiku").unwrap();
        let agent =
            |id, name: &str, role| Agent::new(id, name.to_owned(), role, spec.clone(), "x".into());
        let mut project = crate::demo::state().projects.remove(0);
        project.max_fix = 3;
        project.agents = vec![
            agent(CHIEF, "chief", Role::Chief),
            agent(LEAD, "lead:web", Role::Lead { repo: 0 }),
            agent(
                WORKER,
                "worker:7",
                Role::Worker {
                    repo: 0,
                    card: CARD,
                },
            ),
        ];
        project.cards = vec![Card {
            id: CARD,
            repo: 0,
            title: "t".to_owned(),
            branch: "b".to_owned(),
            worktree: "x".into(),
            worker: WORKER,
            issue: None,
            pr: None,
            kind: Kind::Working,
            label: String::new(),
            updated: 1000,
            needs_user: false,
            needs_label: String::new(),
            done: false,
            finished: Some(false),
            last_alert: String::new(),
            fix_attempts: 0,
            merged: false,
            merged_at: 0,
            closed: false,
            reopen_issue: false,
            review: Default::default(),
            told: Vec::new(),
            metrics: Default::default(),
            design: Default::default(),
            marks: Default::default(),
        }];
        project
    }

    fn pr(state: &str, failed: u32) -> PrInfo {
        PrInfo {
            number: 12,
            branch: "b".to_owned(),
            state: state.to_owned(),
            review: String::new(),
            mergeable: "MERGEABLE".to_owned(),
            checks_total: 1,
            checks_passed: 1 - failed,
            checks_failed: failed,
        }
    }

    fn mail(project: &Project, id: AgentId) -> Vec<String> {
        project.agent(id).unwrap().inbox.iter().cloned().collect()
    }

    /// The lead and the orchestrator got exactly these, the worker nothing.
    fn told(project: &Project, expected: &[&str]) {
        let expected: Vec<String> = expected
            .iter()
            .map(|text| format!("[from system] {text}"))
            .collect();
        assert_eq!(mail(project, LEAD), expected);
        assert_eq!(mail(project, CHIEF), expected);
        assert!(mail(project, WORKER).is_empty());
    }

    #[test]
    fn each_event_has_its_message_and_is_told_once() {
        let worker = || "worker:7".to_owned();
        let cases = [
            (Event::PrMerged { number: 12 }, "PR #12 merged, slot free"),
            (
                Event::ChecksFailed {
                    number: 12,
                    tries: 3,
                },
                "PR #12: checks still fail after 3 fix tries",
            ),
            (
                Event::NoPr { worker: worker() },
                "worker:7 ended its turn without a PR",
            ),
            (
                Event::Paused { worker: worker() },
                "worker:7 is paused by a usage limit",
            ),
            (
                Event::Resumed { worker: worker() },
                "worker:7 resumed after a usage limit",
            ),
        ];
        for (event, text) in cases {
            let mut project = project();
            assert_eq!(receivers(&project, 0), [LEAD, CHIEF]);
            tell(&mut project, CARD, &event);
            tell(&mut project, CARD, &event);
            told(&project, &[text]);
        }
    }

    #[test]
    fn what_was_told_survives_a_save_and_load() {
        let mut project = project();
        after_poll(&mut project, 0, &[pr("MERGED", 0)], 1000);
        let saved = serde_json::to_string(&project).unwrap();
        let mut loaded: Project = serde_json::from_str(&saved).unwrap();
        after_poll(&mut loaded, 0, &[pr("MERGED", 0)], 1000);
        told(&loaded, &["PR #12 merged, slot free"]);
    }

    #[test]
    fn a_second_pause_is_told_again() {
        let mut project = project();
        let worker = "worker:7".to_owned();
        let paused = Event::Paused {
            worker: worker.clone(),
        };
        let resumed = Event::Resumed { worker };
        for event in [&paused, &resumed, &paused, &resumed] {
            tell(&mut project, CARD, event);
        }
        assert_eq!(mail(&project, LEAD).len(), 4);
    }

    #[test]
    fn a_merged_pr_is_found() {
        let mut project = project();
        after_poll(&mut project, 0, &[pr("MERGED", 0)], 1000);
        after_poll(&mut project, 0, &[pr("MERGED", 0)], 1000);
        told(&project, &["PR #12 merged, slot free"]);
    }

    #[test]
    fn failing_checks_are_told_only_after_the_last_fix_try() {
        let mut project = project();
        let failing = [pr("OPEN", 1)];
        project.cards[0].fix_attempts = 2;
        after_poll(&mut project, 0, &failing, 1000);
        told(&project, &[]);
        // The last try is still running.
        project.cards[0].fix_attempts = 3;
        project.agents[2].busy = true;
        after_poll(&mut project, 0, &failing, 1000);
        told(&project, &[]);
        project.agents[2].busy = false;
        after_poll(&mut project, 0, &failing, 1000);
        after_poll(&mut project, 0, &failing, 1000);
        told(&project, &["PR #12: checks still fail after 3 fix tries"]);
    }

    #[test]
    fn a_worker_the_user_stopped_is_not_reported_as_without_a_pr() {
        let mut project = project();
        project.cards[0].kind = Kind::NeedsYou;
        crate::resume::user_stopped(&mut project.agents[2]);
        after_poll(&mut project, 0, &[], 3000);
        told(&project, &[]);
        // Once the user writes, it counts again.
        crate::resume::user_wrote(&mut project.agents[2]);
        after_poll(&mut project, 0, &[], 3000);
        told(&project, &["worker:7 ended its turn without a PR"]);
    }

    #[test]
    fn a_task_finished_by_report_is_not_told_as_without_a_pr() {
        for column in [Kind::NeedsYou, Kind::Ready] {
            let mut project = project();
            project.cards[0].kind = column;
            project.cards[0].finished = Some(true);
            after_poll(&mut project, 0, &[], 1000 + SETTLE);
            told(&project, &[]);
        }
    }

    #[test]
    fn a_turn_without_a_pr_is_told_once_it_is_sure() {
        let mut project = project();
        // Still working.
        project.agents[2].busy = true;
        after_poll(&mut project, 0, &[], 2000);
        project.agents[2].busy = false;
        project.cards[0].kind = Kind::NeedsYou;
        project.agents[2].turn_ended = 1000;
        // Just stopped: an older poll may be the one that answered.
        after_poll(&mut project, 0, &[], 1000 + SETTLE - 1);
        // There is a pull request after all.
        after_poll(&mut project, 0, &[pr("OPEN", 0)], 2000);
        // The user was already asked.
        project.cards[0].needs_user = true;
        after_poll(&mut project, 0, &[], 2000);
        told(&project, &[]);
        project.cards[0].needs_user = false;
        after_poll(&mut project, 0, &[], 1000 + SETTLE);
        after_poll(&mut project, 0, &[], 3000);
        told(&project, &["worker:7 ended its turn without a PR"]);
    }
}
