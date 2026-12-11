//! Heartbeat: when work is open and the lead (or the orchestrator) has done
//! nothing for a while, the app starts a turn for it with a short status.

use std::collections::HashMap;
use std::time::Instant;

use iced::Task;

use crate::github::{self, Issue};
use crate::model::{AgentId, Column, Project, Role};
use crate::{App, Message};

/// Minutes of quiet before a heartbeat, unless the user picks another number.
pub fn default_minutes() -> u32 {
    10
}

/// `idle`: minutes the lead has been quiet. `minutes`: the setting, 0 is off.
/// `running`: it has a turn now, is about to get one, or waits for the user.
pub fn should_fire(
    unfinished: usize,
    free_slots: usize,
    open_issues: usize,
    idle: u64,
    minutes: u32,
    running: bool,
) -> bool {
    let open_work = unfinished > 0 || (free_slots > 0 && open_issues > 0);
    minutes > 0 && !running && idle >= u64::from(minutes) && open_work
}

/// Since when each lead has been quiet.
#[derive(Default)]
pub struct Quiet(HashMap<(usize, AgentId), Instant>);

impl Quiet {
    /// Whole minutes of quiet. A running agent starts again from zero.
    fn minutes(&mut self, key: (usize, AgentId), running: bool, now: Instant) -> u64 {
        if running {
            self.restart(key, now);
        }
        let since = *self.0.entry(key).or_insert(now);
        now.saturating_duration_since(since).as_secs() / 60
    }

    fn restart(&mut self, key: (usize, AgentId), now: Instant) {
        self.0.insert(key, now);
    }
}

/// The agent that gets the heartbeat of a repo: its lead, else the
/// orchestrator.
fn target(project: &Project, repo: usize) -> Option<AgentId> {
    let agent = project.lead_of(repo).or_else(|| project.chief())?;
    // One that never had a turn has no plan to follow up on.
    agent.primed.then_some(agent.id)
}

fn running(project: &Project, id: AgentId) -> bool {
    project
        .agent(id)
        .is_none_or(|a| a.busy || a.needs_user || !a.inbox.is_empty())
}

fn unfinished(project: &Project, repo: usize) -> usize {
    project
        .cards
        .iter()
        .filter(|c| c.repo == repo && !c.merged)
        .count()
}

/// How many more workers may start in a repo.
fn free_slots(project: &Project, repo: usize) -> usize {
    let (mut all, mut here) = (0, 0);
    for agent in project.agents.iter().filter(|a| a.busy) {
        if let Role::Worker { repo: r, .. } = agent.role {
            all += 1;
            here += usize::from(r == repo);
        }
    }
    let free = project.max_running.saturating_sub(all);
    match project.repos.get(repo).map_or(0, |r| r.max_workers) {
        0 => free,
        limit => free.min(limit.saturating_sub(here)),
    }
}

/// Open issues nobody works on yet. Epics (issues with sub-issues) do not count.
fn open_issues(project: &Project, repo: usize, issues: &[Issue]) -> usize {
    let taken = |number| {
        project
            .cards
            .iter()
            .any(|c| c.repo == repo && !c.merged && c.issue == Some(number))
    };
    issues
        .iter()
        .filter(|i| i.open && i.sub_total == 0 && !taken(i.number))
        .count()
}

/// The short report the heartbeat turn starts with.
pub fn status_text(project: &Project, repo: usize) -> String {
    let cards = || project.cards.iter().filter(|c| c.repo == repo);
    let columns: Vec<String> = Column::ALL
        .iter()
        .map(|column| {
            let count = cards().filter(|c| c.column == *column).count();
            format!("{} {count}", project.lane_title(*column))
        })
        .collect();
    let idle: Vec<&str> = project
        .agents
        .iter()
        .filter(|a| !a.busy && matches!(a.role, Role::Worker { repo: r, .. } if r == repo))
        .map(|a| a.name.as_str())
        .collect();
    let waiting: Vec<String> = cards()
        .filter(|c| !c.merged)
        .filter_map(|c| c.pr.as_ref())
        .filter(|pr| pr.state == "OPEN" && pr.review != "APPROVED")
        .map(|pr| format!("#{}", pr.number))
        .collect();
    let list = |items: &[&str]| match items {
        [] => "none".to_owned(),
        _ => items.join(", "),
    };
    let waiting: Vec<&str> = waiting.iter().map(String::as_str).collect();
    format!(
        "Heartbeat: you have been idle and work is still open. Move it forward; if everything is waiting on someone else, end your turn.\nCards: {}\nIdle workers: {}\nFree worker slots: {}\nPRs waiting for review: {}",
        columns.join(", "),
        list(&idle),
        free_slots(project, repo),
        list(&waiting),
    )
}

impl App {
    /// Wakes every lead that has been quiet too long while work is open.
    pub(crate) fn heartbeat(&mut self) -> Task<Message> {
        let now = Instant::now();
        let mut tasks = Vec::new();
        for pi in 0..self.state.projects.len() {
            for repo in 0..self.state.projects[pi].repos.len() {
                let project = &self.state.projects[pi];
                let Some(id) = target(project, repo) else {
                    continue;
                };
                let running = running(project, id);
                let idle = self.quiet.minutes((pi, id), running, now);
                let (open, free) = (unfinished(project, repo), free_slots(project, repo));
                let minutes = project.heartbeat_minutes;
                if should_fire(open, free, 0, idle, minutes, running) {
                    self.quiet.restart((pi, id), now);
                    tasks.push(self.beat(pi, repo, id));
                } else if should_fire(open, free, 1, idle, minutes, running) {
                    // Only open issues could make this work: ask GitHub, and
                    // not again until the quiet time has passed once more.
                    self.quiet.restart((pi, id), now);
                    let path = project.repos[repo].path.clone();
                    tasks.push(Task::perform(github::list_issues(path), move |found| {
                        Message::HeartbeatIssues(pi, repo, found)
                    }));
                }
            }
        }
        Task::batch(tasks)
    }

    /// GitHub answered: wake the lead if an issue is waiting for a worker.
    pub(crate) fn heartbeat_issues(
        &mut self,
        pi: usize,
        repo: usize,
        found: Result<Vec<Issue>, String>,
    ) -> Task<Message> {
        // A failed look-up is tried again after the next quiet time.
        let (Some(project), Ok(issues)) = (self.state.projects.get(pi), found) else {
            return Task::none();
        };
        let Some(id) = target(project, repo) else {
            return Task::none();
        };
        // The quiet time was checked before asking.
        let minutes = project.heartbeat_minutes;
        let fire = should_fire(
            unfinished(project, repo),
            free_slots(project, repo),
            open_issues(project, repo, &issues),
            u64::from(minutes),
            minutes,
            running(project, id),
        );
        if fire {
            self.beat(pi, repo, id)
        } else {
            Task::none()
        }
    }

    fn beat(&mut self, pi: usize, repo: usize, id: AgentId) -> Task<Message> {
        let project = &mut self.state.projects[pi];
        let text = status_text(project, repo);
        project.deliver(id, "system", &text);
        self.after_change(pi)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn nothing_open_means_no_heartbeat() {
        assert!(!should_fire(0, 5, 0, 60, 10, false));
        // Issues waiting, but no worker could take one.
        assert!(!should_fire(0, 0, 3, 60, 10, false));
    }

    #[test]
    fn not_before_the_quiet_time() {
        assert!(!should_fire(1, 5, 0, 9, 10, false));
    }

    #[test]
    fn zero_turns_it_off() {
        assert!(!should_fire(1, 5, 2, 600, 0, false));
    }

    #[test]
    fn not_while_running() {
        assert!(!should_fire(1, 5, 2, 60, 10, true));
    }

    #[test]
    fn open_work_and_enough_quiet_fires() {
        assert!(should_fire(1, 0, 0, 10, 10, false));
        assert!(should_fire(0, 1, 1, 10, 10, false));
    }

    #[test]
    fn fires_again_only_after_another_quiet_time() {
        let mut quiet = Quiet::default();
        let start = Instant::now();
        let at = |minutes: u64| start + Duration::from_secs(minutes * 60);
        let fire = |idle| should_fire(1, 0, 0, idle, 10, false);
        let key = (0, 1);
        assert!(!fire(quiet.minutes(key, false, at(0))));
        assert!(fire(quiet.minutes(key, false, at(10))));
        quiet.restart(key, at(10));
        assert!(!fire(quiet.minutes(key, false, at(19))));
        assert!(fire(quiet.minutes(key, false, at(20))));
        // A turn of its own starts the clock again too.
        assert_eq!(quiet.minutes(key, true, at(25)), 0);
        assert_eq!(quiet.minutes(key, false, at(30)), 5);
    }

    #[test]
    fn status_counts_cards_workers_slots_and_reviews() {
        let mut project = crate::demo::state().projects.remove(0);
        project.refresh_cards();
        for agent in &mut project.agents {
            agent.busy = false;
        }
        let text = status_text(&project, 0);
        for column in Column::ALL {
            let count = project
                .cards
                .iter()
                .filter(|c| c.repo == 0 && c.column == column)
                .count();
            assert!(
                text.contains(&format!("{} {count}", column.title())),
                "{text}"
            );
        }
        let worker = project
            .agents
            .iter()
            .find(|a| matches!(a.role, Role::Worker { repo: 0, .. }))
            .unwrap();
        assert!(text.contains(&worker.name), "{text}");
        assert!(text.contains("Free worker slots: 5"), "{text}");
        let pr = project
            .cards
            .iter()
            .filter(|c| c.repo == 0 && !c.merged)
            .filter_map(|c| c.pr.as_ref())
            .find(|pr| pr.state == "OPEN" && pr.review != "APPROVED")
            .unwrap();
        assert!(text.contains(&format!("#{}", pr.number)), "{text}");
    }

    #[test]
    fn epics_and_taken_issues_are_not_waiting() {
        let mut project = crate::demo::state().projects.remove(0);
        project.cards[0].issue = Some(1);
        project.cards[0].merged = false;
        let repo = project.cards[0].repo;
        let issue = |number, open, sub_total| Issue {
            number,
            open,
            sub_total,
            ..Issue::default()
        };
        let issues = [
            issue(1, true, 0),
            issue(2, true, 3),
            issue(3, false, 0),
            issue(4, true, 0),
        ];
        assert_eq!(open_issues(&project, repo, &issues), 1);
    }
}
