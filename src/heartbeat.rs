//! Scheduled check-ins, like a cron job. The orchestrator's check looks at the
//! team leads, a lead's check looks at its workers. The app does the looking
//! itself, which costs no tokens, and starts a turn for the one checking only
//! when it finds something to act on.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use iced::Task;

use crate::github::{self, Issue};
use crate::model::{self, Agent, AgentId, Column, Project, Role};
use crate::{App, Message};

/// An open turn this old, with mail waiting, is stuck.
const STUCK: Duration = Duration::from_secs(10 * 60);

/// How often the orchestrator checks the leads, unless the user says otherwise.
pub fn default_chief_minutes() -> u32 {
    3
}

/// How often a lead checks its workers, unless the user says otherwise.
pub fn default_lead_minutes() -> u32 {
    5
}

/// Something a check found. The key stays the same while the same thing is
/// wrong, so nobody is woken twice for it.
#[derive(Debug, Clone)]
pub struct Finding {
    key: String,
    text: String,
}

fn finding(key: String, text: String) -> Finding {
    Finding { key, text }
}

/// What the checks remember between two looks. Nothing here is saved.
#[derive(Default)]
pub struct Watch {
    /// When each checker last looked.
    checked: HashMap<(usize, AgentId), Instant>,
    /// The turn each agent is in, and since when.
    busy: HashMap<(usize, AgentId), (u64, Instant)>,
    /// Since when mail has been waiting for each agent.
    mail: HashMap<(usize, AgentId), Instant>,
    /// What each checker was already told.
    told: HashMap<(usize, AgentId), HashSet<String>>,
    /// How much each checker's last look found.
    found: HashMap<(usize, AgentId), usize>,
    /// The line the board shows, per project.
    lines: HashMap<usize, String>,
}

impl Watch {
    pub fn line(&self, pi: usize) -> Option<&str> {
        self.lines.get(&pi).map(String::as_str)
    }

    /// Notes the turn an agent is in (`None`: no turn) and if mail waits.
    fn observe(&mut self, key: (usize, AgentId), turn: Option<u64>, mail: bool, now: Instant) {
        match turn {
            Some(turn) => {
                if self.busy.get(&key).is_none_or(|(known, _)| *known != turn) {
                    self.busy.insert(key, (turn, now));
                }
            }
            None => {
                self.busy.remove(&key);
            }
        }
        if mail {
            self.mail.entry(key).or_insert(now);
        } else {
            self.mail.remove(&key);
        }
    }

    fn stuck(&self, key: (usize, AgentId), now: Instant) -> bool {
        self.mail.contains_key(&key)
            && self
                .busy
                .get(&key)
                .is_some_and(|(_, since)| now.saturating_duration_since(*since) > STUCK)
    }

    fn mail_age(&self, key: (usize, AgentId), now: Instant) -> Duration {
        self.mail.get(&key).map_or(Duration::ZERO, |since| {
            now.saturating_duration_since(*since)
        })
    }

    /// True when it is time for this checker to look again. 0 minutes is off.
    fn due(&mut self, key: (usize, AgentId), minutes: u32, now: Instant) -> bool {
        if minutes == 0 {
            self.checked.remove(&key);
            self.found.remove(&key);
            return false;
        }
        let last = self.checked.entry(key).or_insert(now);
        let due = now.saturating_duration_since(*last) >= every(minutes);
        if due {
            *last = now;
        }
        due
    }

    /// Keeps the result of a look and says if the checker should be woken.
    /// `free`: it could take a turn now. `queued_known`: GitHub was asked, so
    /// the list also says if issues are still waiting.
    fn wake(
        &mut self,
        key: (usize, AgentId),
        findings: &[Finding],
        free: bool,
        queued_known: bool,
    ) -> bool {
        self.found.insert(key, findings.len());
        let told = self.told.entry(key).or_default();
        let wake = free && findings.iter().any(|f| !told.contains(&f.key));
        // What is solved is forgotten, so it counts as new if it comes back.
        told.retain(|old| {
            findings.iter().any(|f| &f.key == old) || (!queued_known && old.starts_with("queued:"))
        });
        if wake {
            told.extend(findings.iter().map(|f| f.key.clone()));
        }
        wake
    }

    pub fn write_line(&mut self, pi: usize, time: &str) {
        let found: usize = self
            .found
            .iter()
            .filter(|((project, _), _)| *project == pi)
            .map(|(_, count)| count)
            .sum();
        self.lines.insert(pi, line(time, found));
    }
}

fn line(time: &str, found: usize) -> String {
    match found {
        0 => format!("Last check {time}: all moving"),
        n => format!("Last check {time}: {n} to act on"),
    }
}

fn every(minutes: u32) -> Duration {
    Duration::from_secs(u64::from(minutes) * 60)
}

/// The agents a checker looks after: the orchestrator the leads, a lead its
/// workers.
fn team<'a>(project: &'a Project, checker: &Agent) -> impl Iterator<Item = &'a Agent> {
    let role = checker.role.clone();
    project
        .agents
        .iter()
        .filter(move |a| match (&role, &a.role) {
            (Role::Chief, Role::Lead { .. }) => true,
            (Role::Lead { repo }, Role::Worker { repo: other, .. }) => repo == other,
            _ => false,
        })
}

/// Questions nobody answered, and mail left unread for a whole interval.
fn waiting(
    project: &Project,
    checker: &Agent,
    mail_age: impl Fn(AgentId) -> Duration,
    minutes: u32,
) -> Vec<Finding> {
    let mut found = Vec::new();
    for agent in team(project, checker) {
        let (id, name) = (agent.id, &agent.name);
        if agent.needs_user {
            found.push(finding(
                format!("ask:{id}"),
                format!("{name} has an unanswered question"),
            ));
        }
        if agent.ready && mail_age(id) >= every(minutes) {
            found.push(finding(
                format!("mail:{id}"),
                format!("{name} has had unread mail for {minutes} min or more"),
            ));
        }
    }
    found
}

/// Cards nobody moves, and pull requests nobody reviews. `now` is Unix seconds.
fn cards(project: &Project, repo: usize, now: u64, minutes: u32) -> Vec<Finding> {
    let mut found = Vec::new();
    for card in project.cards.iter().filter(|c| c.repo == repo && !c.merged) {
        let worker = project.agent(card.worker);
        let working = worker.is_some_and(|a| a.busy || !a.inbox.is_empty() || a.needs_user);
        let age = now.saturating_sub(card.updated);
        if working || card.needs_user || age < every(minutes).as_secs() {
            continue;
        }
        let name = worker.map_or("a worker", |a| a.name.as_str());
        let review = card.pr.as_ref().filter(|pr| {
            pr.state == "OPEN"
                && pr.review != "APPROVED"
                && matches!(card.column, Column::InReview | Column::Ready)
        });
        // `events` already told the lead about a missing PR or failing checks.
        let told = !card.told.is_empty() && card.pr.as_ref().is_none_or(|pr| pr.checks_failed > 0);
        if let Some(pr) = review {
            found.push(finding(
                format!("review:{}", pr.number),
                format!("PR #{} ({name}) is waiting for review", pr.number),
            ));
        } else if card.column == Column::NeedsYou && !told {
            found.push(finding(
                format!("idle:{}:{}", card.id, card.label),
                format!("{name} is idle on \"{}\": {}", card.title, card.label),
            ));
        }
    }
    found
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

/// A free slot while open issues wait for a worker. Epics (issues with
/// sub-issues) and issues that have a card do not count.
fn queued(project: &Project, repo: usize, issues: &[Issue]) -> Option<Finding> {
    let taken = |number| {
        project
            .cards
            .iter()
            .any(|c| c.repo == repo && !c.merged && c.issue == Some(number))
    };
    let mut numbers: Vec<u64> = issues
        .iter()
        .filter(|i| i.open && i.sub_total == 0 && !taken(i.number))
        .map(|i| i.number)
        .collect();
    numbers.sort_unstable();
    let free = free_slots(project, repo);
    if free == 0 || numbers.is_empty() {
        return None;
    }
    let list: Vec<String> = numbers.iter().map(|n| format!("#{n}")).collect();
    Some(finding(
        format!("queued:{}", list.join(",")),
        format!(
            "{free} free worker slot(s), open issues: {}",
            list.join(", ")
        ),
    ))
}

/// The short picture of one repo that goes with the findings.
pub fn status_text(project: &Project, repo: usize) -> String {
    let cards = || project.cards.iter().filter(|c| c.repo == repo);
    let columns: Vec<String> = Column::ALL
        .iter()
        .map(|column| {
            let count = cards().filter(|c| c.column == *column).count();
            format!("{} {count}", project.lane_title(*column))
        })
        .collect();
    let idle: Vec<String> = project
        .agents
        .iter()
        .filter(|a| !a.busy && matches!(a.role, Role::Worker { repo: r, .. } if r == repo))
        .map(|a| a.name.clone())
        .collect();
    let waiting: Vec<String> = cards()
        .filter(|c| !c.merged)
        .filter_map(|c| c.pr.as_ref())
        .filter(|pr| pr.state == "OPEN" && pr.review != "APPROVED")
        .map(|pr| format!("#{}", pr.number))
        .collect();
    let list = |items: Vec<String>| match items.is_empty() {
        true => "none".to_owned(),
        false => items.join(", "),
    };
    let name = project.repos.get(repo).map_or("", |r| r.name.as_str());
    format!(
        "Repo {name}\nCards: {}\nIdle workers: {}\nFree worker slots: {}\nPRs waiting for review: {}",
        columns.join(", "),
        list(idle),
        free_slots(project, repo),
        list(waiting),
    )
}

/// The turn a check starts.
fn message(project: &Project, checker: &Agent, findings: &[Finding]) -> String {
    let mut text = "Scheduled check. Act on these; if one can only wait, leave it.".to_owned();
    for found in findings {
        text.push_str("\n- ");
        text.push_str(&found.text);
    }
    if let Role::Lead { repo } = checker.role {
        text.push('\n');
        text.push_str(&status_text(project, repo));
    }
    text
}

/// It can be woken: it had a turn before and has none now or coming.
fn free(agent: &Agent) -> bool {
    agent.primed && !agent.busy && agent.inbox.is_empty()
}

impl App {
    /// Runs every check that is due. Called often; most calls do nothing.
    pub(crate) fn heartbeat(&mut self) -> Task<Message> {
        let now = Instant::now();
        let mut tasks = Vec::new();
        for (pi, project) in self.state.projects.iter().enumerate() {
            for agent in &project.agents {
                let key = (pi, agent.id);
                let turn = self.turns.get(&key).map(|turn| turn.number);
                self.watch.observe(key, turn, !agent.inbox.is_empty(), now);
            }
        }
        for pi in 0..self.state.projects.len() {
            let project = &self.state.projects[pi];
            let checkers: Vec<(AgentId, u32)> = project
                .agents
                .iter()
                .filter_map(|a| match a.role {
                    Role::Chief => Some((a.id, project.chief_check_minutes)),
                    Role::Lead { .. } => Some((a.id, project.lead_check_minutes)),
                    Role::Worker { .. } => None,
                })
                .collect();
            for (id, minutes) in checkers {
                if self.watch.due((pi, id), minutes, now) {
                    tasks.push(self.check(pi, id, now));
                }
            }
        }
        Task::batch(tasks)
    }

    /// One checker's look: first free stuck agents, then report.
    fn check(&mut self, pi: usize, id: AgentId, now: Instant) -> Task<Message> {
        let project = &self.state.projects[pi];
        let Some(checker) = project.agent(id) else {
            return Task::none();
        };
        let mut stuck: Vec<AgentId> = team(project, checker).map(|a| a.id).collect();
        // Nobody checks on the orchestrator, so its own check does.
        if checker.role == Role::Chief {
            stuck.push(id);
        }
        stuck.retain(|agent| self.watch.stuck((pi, *agent), now));
        let mut found = Vec::new();
        let mut tasks = Vec::new();
        for &agent in &stuck {
            let turn = self.watch.busy.remove(&(pi, agent)).map_or(0, |b| b.0);
            self.interrupt(pi, agent);
            if let Some(agent) = self.state.projects[pi].agent_mut(agent) {
                agent.notes.push(
                    "The app stopped your last turn: it ran for over 10 minutes with mail waiting. Read the mail, then carry on.".to_owned(),
                );
                if agent.id != id {
                    found.push(finding(
                        format!("stuck:{}:{turn}", agent.id),
                        format!("{} was stuck and has been interrupted", agent.name),
                    ));
                }
            }
        }
        if !stuck.is_empty() {
            tasks.push(self.after_change(pi));
        }

        let project = &self.state.projects[pi];
        let Some(checker) = project.agent(id) else {
            return Task::batch(tasks);
        };
        let minutes = match checker.role {
            Role::Chief => project.chief_check_minutes,
            _ => project.lead_check_minutes,
        };
        found.extend(waiting(
            project,
            checker,
            |agent| self.watch.mail_age((pi, agent), now),
            minutes,
        ));
        if let Role::Lead { repo } = checker.role {
            found.extend(cards(project, repo, model::now(), minutes));
            // Ask GitHub for queued work only when it could be acted on.
            if free(checker)
                && free_slots(project, repo) > 0
                && let Some(path) = project.repos.get(repo).map(|r| r.path.clone())
            {
                tasks.push(Task::perform(github::list_issues(path), move |issues| {
                    Message::HeartbeatIssues(pi, id, found, issues)
                }));
                return Task::batch(tasks);
            }
        }
        tasks.push(self.report_check(pi, id, found, false));
        Task::batch(tasks)
    }

    /// GitHub answered a lead's check.
    pub(crate) fn heartbeat_issues(
        &mut self,
        pi: usize,
        id: AgentId,
        mut found: Vec<Finding>,
        issues: Result<Vec<Issue>, String>,
    ) -> Task<Message> {
        let Some(project) = self.state.projects.get(pi) else {
            return Task::none();
        };
        let Some(Role::Lead { repo }) = project.agent(id).map(|a| a.role.clone()) else {
            return Task::none();
        };
        // A failed look-up is simply tried again at the next check.
        let known = issues.is_ok();
        if let Ok(issues) = issues {
            found.extend(queued(project, repo, &issues));
        }
        self.report_check(pi, id, found, known)
    }

    fn report_check(
        &mut self,
        pi: usize,
        id: AgentId,
        found: Vec<Finding>,
        queued_known: bool,
    ) -> Task<Message> {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        let Some(checker) = project.agent(id) else {
            return Task::none();
        };
        let wake = self
            .watch
            .wake((pi, id), &found, free(checker), queued_known);
        let time = chrono::Local::now().format("%H:%M").to_string();
        self.watch.write_line(pi, &time);
        if !wake {
            return Task::none();
        }
        let text = message(project, checker, &found);
        project.deliver(id, "system", &text);
        self.after_change(pi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    fn demo() -> Project {
        let mut project = crate::demo::state().projects.remove(0);
        for agent in &mut project.agents {
            agent.busy = false;
            agent.needs_user = false;
            agent.inbox.clear();
        }
        project
    }

    fn lead(project: &Project) -> Agent {
        project.lead_of(0).unwrap().clone()
    }

    fn one(key: &str) -> Vec<Finding> {
        vec![finding(key.to_owned(), key.to_owned())]
    }

    #[test]
    fn checks_run_on_their_own_clock() {
        let mut watch = Watch::default();
        let start = Instant::now();
        assert!(!watch.due((0, 1), 3, start));
        assert!(!watch.due((0, 1), 3, start + 2 * MINUTE));
        assert!(watch.due((0, 1), 3, start + 3 * MINUTE));
        assert!(!watch.due((0, 1), 3, start + 4 * MINUTE));
        assert!(watch.due((0, 1), 3, start + 6 * MINUTE));
        assert!(!watch.due((0, 2), 0, start + 60 * MINUTE));
    }

    #[test]
    fn stuck_needs_a_long_turn_and_waiting_mail() {
        let mut watch = Watch::default();
        let start = Instant::now();
        let later = start + 11 * MINUTE;
        watch.observe((0, 1), Some(1), false, start);
        assert!(!watch.stuck((0, 1), later));
        watch.observe((0, 1), Some(1), true, start + 5 * MINUTE);
        assert!(!watch.stuck((0, 1), start + 10 * MINUTE));
        assert!(watch.stuck((0, 1), later));
        // A new turn starts its own clock.
        watch.observe((0, 1), Some(2), true, later);
        assert!(!watch.stuck((0, 1), later));
    }

    #[test]
    fn nobody_is_woken_twice_for_the_same_thing() {
        let mut watch = Watch::default();
        let key = (0, 1);
        assert!(!watch.wake(key, &[], true, true));
        assert!(!watch.wake(key, &one("ask:2"), false, true));
        assert!(watch.wake(key, &one("ask:2"), true, true));
        assert!(!watch.wake(key, &one("ask:2"), true, true));
        // Solved, then back again.
        assert!(!watch.wake(key, &[], true, true));
        assert!(watch.wake(key, &one("ask:2"), true, true));
        // Without asking GitHub, queued issues are not forgotten.
        assert!(watch.wake(key, &one("queued:#4"), true, true));
        assert!(!watch.wake(key, &[], false, false));
        assert!(!watch.wake(key, &one("queued:#4"), true, true));
    }

    #[test]
    fn the_board_line_says_what_the_last_check_saw() {
        let mut watch = Watch::default();
        watch.write_line(0, "12:31");
        assert_eq!(watch.line(0), Some("Last check 12:31: all moving"));
        watch.wake((0, 1), &one("ask:2"), true, true);
        watch.write_line(0, "12:34");
        assert_eq!(watch.line(0), Some("Last check 12:34: 1 to act on"));
        assert_eq!(watch.line(1), None);
    }

    #[test]
    fn questions_and_old_mail_are_found() {
        let project = demo();
        let lead = lead(&project);
        assert!(waiting(&project, &lead, |_| Duration::ZERO, 5).is_empty());

        let mut project = demo();
        let worker = team(&project, &lead).next().unwrap().id;
        project.agent_mut(worker).unwrap().needs_user = true;
        let found = waiting(&project, &lead, |_| 5 * MINUTE, 5);
        assert!(found.iter().any(|f| f.key == format!("ask:{worker}")));
        assert!(found.iter().any(|f| f.key == format!("mail:{worker}")));
        // The orchestrator looks at leads, not at workers.
        let chief = project.chief().unwrap();
        let found = waiting(&project, chief, |_| Duration::ZERO, 3);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn idle_cards_and_reviews_are_found_after_the_interval() {
        let mut project = demo();
        project.cards.truncate(2);
        for card in &mut project.cards {
            card.repo = 0;
            card.merged = false;
            card.needs_user = false;
            card.updated = 1000;
        }
        project.cards[0].pr = None;
        project.cards[0].column = Column::NeedsYou;
        project.cards[1].pr = Some(crate::model::PrInfo {
            number: 7,
            branch: String::new(),
            state: "OPEN".to_owned(),
            review: String::new(),
            mergeable: String::new(),
            checks_total: 0,
            checks_passed: 0,
            checks_failed: 0,
        });
        project.cards[1].column = Column::InReview;
        assert!(cards(&project, 0, 1000 + 299, 5).is_empty());
        let found = cards(&project, 0, 1000 + 300, 5);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[1].key, "review:7");
        project.cards[0].told = vec!["worker:1 ended its turn without a PR".to_owned()];
        assert_eq!(cards(&project, 0, 1000 + 300, 5).len(), 1);
    }

    #[test]
    fn queued_work_needs_a_free_slot_and_a_free_issue() {
        let mut project = demo();
        let repo = project.cards[0].repo;
        project.cards[0].issue = Some(1);
        project.cards[0].merged = false;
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
        assert_eq!(queued(&project, repo, &issues).unwrap().key, "queued:#4");
        assert!(queued(&project, repo, &issues[..3]).is_none());
        project.max_running = 0;
        assert!(queued(&project, repo, &issues).is_none());
    }

    #[test]
    fn the_turn_lists_findings_and_the_repo() {
        let mut project = demo();
        project.refresh_cards();
        let lead = lead(&project);
        let text = message(&project, &lead, &one("PR #7 is waiting"));
        assert!(text.contains("- PR #7 is waiting"), "{text}");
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
        assert!(text.contains("Free worker slots: 5"), "{text}");
        assert!(text.contains("Idle workers: worker:"), "{text}");
    }
}
