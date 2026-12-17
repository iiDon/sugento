//! Scheduled check-ins, like a cron job. The orchestrator's check looks at the
//! team leads, a lead's check looks at its workers. The app does the looking
//! itself, which costs no tokens, and starts a turn for the one checking only
//! when it finds something to act on.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use iced::Task;

use crate::github::{self, Issue};
use crate::model::{self, Agent, AgentId, Card, Kind, Mode, Project, Role, Who};
use crate::{App, Message, resume, status};

/// An open turn with no tool call open and no stream event for this long,
/// with mail waiting, is stuck.
const STUCK: Duration = Duration::from_secs(10 * 60);

/// A tool call open this long, with mail waiting, may be interrupted, but
/// only if the tool and what it started also used no CPU for `STUCK`. A
/// long command that works (a build, a test run) is busy, not stuck.
const TOOL_CAP: Duration = Duration::from_secs(45 * 60);

/// A quiet turn shows this on its card once it has been silent this long.
const QUIET_SHOWN: Duration = Duration::from_secs(5 * 60);

/// At most this many automatic stuck interrupts per agent per `INTERRUPT_SPAN`.
const MAX_INTERRUPTS: usize = 3;
const INTERRUPT_SPAN: Duration = Duration::from_secs(60 * 60);

/// With mail waiting, a turn with no stream event for this long is stuck,
/// whatever the CPU says: a tool in a busy loop must not run for ever.
pub(crate) const NO_EVENT_CEILING: Duration = Duration::from_secs(90 * 60);

/// A rise of CPU time at least this big between two looks is a sign of life.
const CPU_LIFE: Duration = Duration::from_millis(50);

/// What the card says after the app's own stuck interrupt.
const RESTARTED_PREFIX: &str = "Restarted: ";

/// What the card's activity line starts with while a turn is quiet.
const QUIET_PREFIX: &str = "Quiet for ";
const CAPPED_TEXT: &str = "Stuck, waiting for the lead or you";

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

#[derive(Default)]
struct Life {
    /// The turn these events belong to.
    turn: u64,
    last_event: Option<Instant>,
    /// The tree's CPU time at the last look, and when it last rose.
    cpu: Option<Duration>,
    cpu_rose: Option<Instant>,
    /// Tool calls that got their result: a repeat does not open them again.
    closed: HashSet<String>,
    open: HashMap<String, Instant>,
}

/// What the checks remember between two looks. Nothing here is saved.
#[derive(Default)]
pub struct Watch {
    /// When each checker last looked.
    checked: HashMap<(usize, AgentId), Instant>,
    /// The turn each agent is in, and since when.
    busy: HashMap<(usize, AgentId), (u64, Instant)>,
    /// What each open turn showed of life: its last stream event and its
    /// tool calls that have no result yet (by id, with when they began).
    live: HashMap<(usize, AgentId), Life>,
    /// When the app interrupted each agent for being stuck.
    interrupts: HashMap<(usize, AgentId), Vec<Instant>>,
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
                    // Events of this turn may have come before this look.
                    if self.live.get(&key).is_some_and(|l| l.turn != turn) {
                        self.live.remove(&key);
                    }
                }
            }
            None => {
                self.busy.remove(&key);
                self.live.remove(&key);
            }
        }
        if mail {
            self.mail.entry(key).or_insert(now);
        } else {
            self.mail.remove(&key);
        }
    }

    /// The turn of this agent showed a sign of life: a stream event.
    pub fn heard(&mut self, key: (usize, AgentId), turn: u64, now: Instant) {
        self.life(key, turn).last_event = Some(now);
    }

    fn life(&mut self, key: (usize, AgentId), turn: u64) -> &mut Life {
        let life = self.live.entry(key).or_default();
        if life.turn != turn {
            *life = Life {
                turn,
                ..Life::default()
            };
        }
        life
    }

    /// The app interrupted this agent just now.
    fn interrupted(&mut self, key: (usize, AgentId), now: Instant) {
        let list = self.interrupts.entry(key).or_default();
        list.retain(|at| now.saturating_duration_since(*at) < INTERRUPT_SPAN);
        list.push(now);
    }

    /// Too many stuck interrupts lately: no more automatic ones.
    fn capped(&self, key: (usize, AgentId), now: Instant) -> bool {
        self.interrupts.get(&key).is_some_and(|list| {
            list.iter()
                .filter(|at| now.saturating_duration_since(**at) < INTERRUPT_SPAN)
                .count()
                >= MAX_INTERRUPTS
        })
    }

    /// The tree's CPU time, as read now. A rise is a sign of life.
    pub fn cpu(&mut self, key: (usize, AgentId), turn: u64, total: Duration, now: Instant) {
        let life = self.life(key, turn);
        if life.cpu.is_some_and(|old| total >= old + CPU_LIFE) {
            life.cpu_rose = Some(now);
        }
        if life.cpu.is_none_or(|old| total > old) {
            life.cpu = Some(total);
        }
    }

    /// A tool call began (`open`) or got its result.
    pub fn tool(&mut self, key: (usize, AgentId), turn: u64, id: &str, open: bool, now: Instant) {
        let life = self.life(key, turn);
        if open {
            if !life.closed.contains(id) {
                life.open.entry(id.to_owned()).or_insert(now);
            }
        } else {
            life.open.remove(id);
            life.closed.insert(id.to_owned());
        }
    }

    /// How long the turn has shown nothing, and since when a tool call is
    /// open (the oldest one).
    fn quiet(&self, key: (usize, AgentId), now: Instant) -> Option<(Duration, Option<Duration>)> {
        let (_, start) = self.busy.get(&key)?;
        let life = self.live.get(&key);
        let last = life
            .and_then(|l| l.last_event)
            .max(life.and_then(|l| l.cpu_rose))
            .map_or(*start, |e| e.max(*start));
        let tool = life.and_then(|l| l.open.values().min());
        Some((
            now.saturating_duration_since(last),
            tool.map(|since| now.saturating_duration_since(*since)),
        ))
    }

    /// Mail waits and the turn shows no life: no event for `STUCK` and no tool
    /// call open, or a tool call open for more than `TOOL_CAP`.
    fn stuck(&self, key: (usize, AgentId), now: Instant) -> bool {
        self.looks_stuck(key, now) && !self.capped(key, now)
    }

    /// How long since the last stream event of the turn (CPU does not count).
    fn no_event_for(&self, key: (usize, AgentId), now: Instant) -> Option<Duration> {
        let (_, start) = self.busy.get(&key)?;
        let last = self.live.get(&key).and_then(|l| l.last_event);
        Some(now.saturating_duration_since(last.map_or(*start, |e| e.max(*start))))
    }

    fn looks_stuck(&self, key: (usize, AgentId), now: Instant) -> bool {
        self.mail.contains_key(&key)
            && (self
                .no_event_for(key, now)
                .is_some_and(|silent| silent > NO_EVENT_CEILING)
                || self
                    .quiet(key, now)
                    .is_some_and(|(quiet, tool)| match tool {
                        // Over the cap and nothing worked for a while: a hung tool.
                        Some(open) => open > TOOL_CAP && quiet > STUCK,
                        None => quiet > STUCK,
                    }))
    }

    /// Puts the quiet text on the card, and takes it off again as soon as the
    /// turn shows life (a stream event, CPU use) or the cap window ends.
    fn show_quiet(&self, key: (usize, AgentId), agent: &mut Agent, now: Instant) {
        match self.quiet_text(key, now) {
            Some(text) => {
                if agent.activity != text {
                    agent.activity = text;
                }
            }
            // The restart reason stays until the agent shows life again.
            None => {
                if agent.activity.starts_with(QUIET_PREFIX) || agent.activity == CAPPED_TEXT {
                    agent.activity.clear();
                }
            }
        }
    }

    /// The card's words for a turn that has been silent a while.
    fn quiet_text(&self, key: (usize, AgentId), now: Instant) -> Option<String> {
        let (quiet, tool) = self.quiet(key, now)?;
        if self.looks_stuck(key, now) && self.capped(key, now) {
            return Some(CAPPED_TEXT.to_owned());
        }
        if quiet < QUIET_SHOWN {
            return None;
        }
        let minutes = quiet.as_secs() / 60;
        Some(match tool {
            Some(_) => format!("{QUIET_PREFIX}{minutes} min, tool still running"),
            None => format!("{QUIET_PREFIX}{minutes} min"),
        })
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

/// Any stream event ends what the card said about a quiet turn.
pub fn clear_quiet(agent: &mut Agent) {
    if agent.activity.starts_with(QUIET_PREFIX)
        || agent.activity.starts_with(RESTARTED_PREFIX)
        || agent.activity == CAPPED_TEXT
    {
        agent.activity.clear();
    }
}

fn line(time: &str, found: usize) -> String {
    match found {
        0 => format!("Checked {time} \u{b7} nothing stuck"),
        n => format!("Checked {time} \u{b7} {n} to act on"),
    }
}

fn every(minutes: u32) -> Duration {
    Duration::from_secs(u64::from(minutes) * 60)
}

/// True when the user cancelled the task of this issue and has not written to
/// the lead since: its open issue is not work to pick up.
fn cancelled(lead: &Agent, issue: u64) -> bool {
    let mark = format!("(issue #{issue})");
    lead.transcript
        .iter()
        .rev()
        .take_while(|entry| entry.who != Who::User)
        .any(|entry| {
            entry.who == Who::System
                && entry.text.starts_with("The user cancelled the task ")
                && entry.text.contains(&mark)
        })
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
    for agent in team(project, checker).filter(|a| !a.stopped_by_user) {
        let (id, name) = (agent.id, &agent.name);
        if agent.needs_user {
            found.push(finding(
                format!("ask:{id}"),
                format!("{name} has an unanswered question"),
            ));
        }
        // Mail held back for a free slot is nothing anyone can act on.
        if agent.busy && mail_age(id) >= every(minutes) {
            found.push(finding(
                format!("mail:{id}"),
                format!("{name} has had unread mail for {minutes} min or more"),
            ));
        }
    }
    found
}

/// What an agent has to do about a card nobody is working on, if anything.
/// A card that only waits for the user is not the agents' business.
fn action(project: &Project, card: &Card, name: &str) -> Option<Finding> {
    // In Autopilot the agents review and merge; otherwise the user does.
    let autopilot = project.mode == Mode::Autopilot;
    let idle = || {
        Some(finding(
            format!("idle:{}:{}", card.id, card.label),
            format!("{name} is idle on \"{}\": {}", card.title, card.label),
        ))
    };
    // `events` already told the lead about a missing PR or failing checks.
    let told = |failed: bool| !card.told.is_empty() && failed;
    let Some(pr) = &card.pr else {
        return if status::stalled(project, card) && !told(true) {
            idle()
        } else {
            None
        };
    };
    if pr.state == "CLOSED" && status::stalled(project, card) {
        // Told once: the key holds the pull request.
        return Some(finding(
            format!("closed:{}:{}", card.id, pr.number),
            format!(
                "PR #{} of {name} on \"{}\" was closed without merging; restart the task or end the card",
                pr.number, card.title
            ),
        ));
    }
    if pr.state != "OPEN" {
        return None;
    }
    if status::stalled(project, card) && pr.placement().2 && !told(pr.checks_failed > 0) {
        return idle();
    }
    match card.kind {
        Kind::Ready if autopilot => Some(finding(
            format!("merge:{}", pr.number),
            format!("PR #{} ({name}) is ready to review and merge", pr.number),
        )),
        Kind::InReview
            if autopilot
                && pr.review == "REVIEW_REQUIRED"
                && pr.checks_passed == pr.checks_total =>
        {
            Some(finding(
                format!("review:{}", pr.number),
                format!("PR #{} ({name}) is waiting for review", pr.number),
            ))
        }
        _ => None,
    }
}

/// Cards that need an agent and have not moved for an interval. `now` is Unix
/// seconds.
fn cards(project: &Project, repo: usize, now: u64, minutes: u32) -> Vec<Finding> {
    let mut found = Vec::new();
    for card in project
        .cards
        .iter()
        .filter(|c| c.repo == repo && !c.is_over())
    {
        let worker = project.agent(card.worker);
        let left_alone = worker
            .is_some_and(|a| a.busy || !a.inbox.is_empty() || a.needs_user || a.stopped_by_user);
        let age = now.saturating_sub(card.updated);
        // A finished worker with no pull request has nothing left to chase.
        let over = card.pr.is_none() && card.is_finished();
        if over || left_alone || card.needs_user || age < every(minutes).as_secs() {
            continue;
        }
        let name = worker.map_or("a worker", |a| a.name.as_str());
        found.extend(action(project, card, name));
    }
    found
}

/// How many more workers may start in a repo.
fn free_slots(project: &Project, repo: usize) -> usize {
    let (mut all, mut here) = (0, 0);
    // One with mail is about to take a slot.
    let taken = |a: &&Agent| a.busy || !a.inbox.is_empty();
    let open = project.agents.iter().filter(|a| !project.archived(a));
    for agent in open.filter(taken) {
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
    // The app starts what is in the task queue by itself (and never what the
    // user cancelled there), so the lead has nothing to do about those.
    let taken = |number| {
        project
            .cards
            .iter()
            .any(|c| c.repo == repo && !c.merged && c.issue == Some(number))
            || project
                .queue
                .iter()
                .any(|item| item.repo == repo && item.issue == number)
    };
    let mut numbers: Vec<u64> = issues
        .iter()
        .filter(|i| i.open && i.sub_total == 0 && !taken(i.number))
        .filter(|i| {
            !project
                .lead_of(repo)
                .is_some_and(|l| cancelled(l, i.number))
        })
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
    let columns: Vec<String> = Kind::ALL
        .iter()
        .map(|column| {
            let count = cards().filter(|c| c.kind == *column).count();
            format!("{} {count}", project.column_title(*column))
        })
        .collect();
    let idle: Vec<String> = project
        .agents
        .iter()
        .filter(|a| !project.archived(a))
        .filter(|a| !a.busy && matches!(a.role, Role::Worker { repo: r, .. } if r == repo))
        .map(|a| a.name.clone())
        .collect();
    let waiting: Vec<String> = cards()
        .filter(|c| !c.is_over())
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
    let mut text = "Scheduled check. Act on these:".to_owned();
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

/// The one short note an agent gets after the app's own stuck interrupt.
fn stuck_note(tool: bool) -> String {
    let why = if tool {
        "a tool call ran for over 45 minutes"
    } else {
        "it sent nothing for over 10 minutes"
    };
    format!(
        "The app stopped your last turn: {why}, and mail was waiting. Read the mail, then carry on."
    )
}

/// What the card says after a stuck interrupt, until output comes.
fn restarted_text(tool: bool, quiet_minutes: u64) -> String {
    match tool {
        true => format!("{RESTARTED_PREFIX}tool idle for {quiet_minutes} min, mail was waiting"),
        false => format!("{RESTARTED_PREFIX}quiet for {quiet_minutes} min, mail was waiting"),
    }
}

/// It can be woken: it had a turn before and has none now or coming.
fn free(agent: &Agent) -> bool {
    agent.primed && !agent.busy && agent.inbox.is_empty() && resume::may_start(agent)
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
            // CPU used by the tool or what it started is a sign of life too.
            for agent in &self.state.projects[pi].agents {
                let key = (pi, agent.id);
                if let Some(turn) = self.turns.get(&key)
                    && let Some(total) = self.watched_tree(key, turn).cpu_time()
                {
                    self.watch.cpu(key, turn.number, total, now);
                }
            }
            // A quiet turn says so on its card instead of looking dead.
            for agent in &mut self.state.projects[pi].agents {
                if agent.busy && !agent.stopped_by_user {
                    self.watch.show_quiet((pi, agent.id), agent, now);
                }
            }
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
        stuck.retain(|agent| {
            project.agent(*agent).is_some_and(|a| !a.stopped_by_user)
                && self.watch.stuck((pi, *agent), now)
        });
        let mut found = Vec::new();
        let mut tasks = Vec::new();
        let mut reasons = Vec::new();
        for &agent in &stuck {
            let tool = self
                .watch
                .quiet((pi, agent), now)
                .is_some_and(|(_, tool)| tool.is_some());
            let quiet = self
                .watch
                .quiet((pi, agent), now)
                .map_or(0, |q| q.0.as_secs() / 60);
            let turn = self.watch.busy.remove(&(pi, agent)).map_or(0, |b| b.0);
            self.watch.live.remove(&(pi, agent));
            self.watch.interrupted((pi, agent), now);
            self.interrupt(pi, agent);
            if let Some(agent) = self.state.projects[pi].agent_mut(agent) {
                // The mail follows in the same new turn; this is no user stop.
                agent.notes.push(stuck_note(tool));
                reasons.push((agent.id, restarted_text(tool, quiet)));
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
            // The new turn cleared the card's line: say why it was restarted.
            for (agent, text) in reasons {
                if let Some(agent) = self.state.projects[pi].agent_mut(agent) {
                    agent.activity = text;
                }
            }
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
    fn a_long_open_tool_call_is_not_stuck() {
        let mut watch = Watch::default();
        let start = Instant::now();
        watch.observe((0, 1), Some(1), true, start);
        watch.tool((0, 1), 1, "t1", true, start + MINUTE);
        assert!(!watch.stuck((0, 1), start + 11 * MINUTE));
        assert!(!watch.stuck((0, 1), start + 40 * MINUTE));
        assert_eq!(
            watch.quiet_text((0, 1), start + 7 * MINUTE).as_deref(),
            Some("Quiet for 7 min, tool still running")
        );
        // Open for 46 minutes and nothing worked: may be interrupted.
        assert!(watch.stuck((0, 1), start + 47 * MINUTE));
        // The result closes it; then quiet time counts again.
        watch.tool((0, 1), 1, "t1", false, start + 20 * MINUTE);
        watch.heard((0, 1), 1, start + 20 * MINUTE);
        assert!(!watch.stuck((0, 1), start + 30 * MINUTE));
        assert!(watch.stuck((0, 1), start + 31 * MINUTE));
    }

    #[test]
    fn a_tool_opened_before_the_first_look_is_remembered() {
        let mut watch = Watch::default();
        let start = Instant::now();
        // The stream speaks first; the heartbeat looks later.
        watch.tool((0, 1), 1, "t1", true, start);
        watch.observe((0, 1), Some(1), true, start + Duration::from_secs(10));
        assert!(!watch.stuck((0, 1), start + 21 * MINUTE));
        // A new turn does not inherit it.
        watch.observe((0, 1), Some(2), true, start + 22 * MINUTE);
        assert!(!watch.stuck((0, 1), start + 22 * MINUTE));
        assert!(watch.stuck((0, 1), start + 33 * MINUTE));
    }

    #[test]
    fn a_working_tool_is_busy_until_the_ceiling_and_an_idle_one_is_stuck_after_the_cap() {
        let mut watch = Watch::default();
        let start = Instant::now();
        watch.observe((0, 1), Some(1), true, start);
        watch.tool((0, 1), 1, "t1", true, start);
        let mut total = Duration::ZERO;
        // A build that uses CPU and sends nothing: busy for 90 minutes.
        for minute in 1..=90 {
            total += Duration::from_secs(20);
            watch.cpu((0, 1), 1, total, start + minute * MINUTE);
            assert!(!watch.stuck((0, 1), start + minute * MINUTE), "{minute}");
        }
        // Whatever the CPU says, 90 minutes without a stream event is stuck.
        total += Duration::from_secs(20);
        watch.cpu((0, 1), 1, total, start + 91 * MINUTE);
        assert!(watch.stuck((0, 1), start + 91 * MINUTE));

        // It hangs: the CPU stops rising at minute 20.
        let mut hung = Watch::default();
        hung.observe((0, 3), Some(1), true, start);
        hung.tool((0, 3), 1, "t", true, start);
        hung.cpu((0, 3), 1, Duration::from_secs(1), start);
        hung.cpu((0, 3), 1, Duration::from_secs(60), start + 20 * MINUTE);
        assert!(!hung.stuck((0, 3), start + 44 * MINUTE));
        assert!(hung.stuck((0, 3), start + 46 * MINUTE));

        // Tiny ticks of an idle process are no life.
        let mut idle = Watch::default();
        idle.observe((0, 2), Some(1), true, start);
        idle.tool((0, 2), 1, "t", true, start);
        idle.cpu((0, 2), 1, Duration::from_secs(1), start);
        let tick = Duration::from_secs(1) + Duration::from_millis(5);
        idle.cpu((0, 2), 1, tick, start + 50 * MINUTE);
        assert!(idle.stuck((0, 2), start + 50 * MINUTE));
    }

    #[test]
    fn cpu_without_an_open_tool_is_life_until_the_ceiling() {
        let mut watch = Watch::default();
        let start = Instant::now();
        watch.observe((0, 1), Some(1), true, start);
        let mut total = Duration::ZERO;
        for minute in 1..=89 {
            total += Duration::from_secs(10);
            watch.cpu((0, 1), 1, total, start + minute * MINUTE);
            assert!(!watch.stuck((0, 1), start + minute * MINUTE), "{minute}");
        }
        total += Duration::from_secs(10);
        watch.cpu((0, 1), 1, total, start + 91 * MINUTE);
        assert!(watch.stuck((0, 1), start + 91 * MINUTE));
    }

    #[test]
    fn a_result_closes_its_call_by_the_id_the_stream_gives() {
        let call = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_9","name":"Bash","input":{}}]},"uuid":"a"}"#;
        let result = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9","content":"ok"}]},"uuid":"b"}"#;
        let mut watch = Watch::default();
        let start = Instant::now();
        watch.observe((0, 1), Some(1), true, start);
        let feed = |line: &str, at: Instant, watch: &mut Watch| {
            for row in crate::stream::parse(line) {
                for block in &row.blocks {
                    match block {
                        crate::stream::Block::ToolCall { .. } => {
                            watch.tool((0, 1), 1, &row.id, true, at)
                        }
                        crate::stream::Block::ToolResult(_) => {
                            watch.tool((0, 1), 1, &row.id, false, at)
                        }
                        crate::stream::Block::Text(_) => {}
                    }
                }
            }
        };
        feed(call, start, &mut watch);
        assert!(watch.quiet((0, 1), start + MINUTE).unwrap().1.is_some());
        feed(result, start + MINUTE, &mut watch);
        assert!(watch.quiet((0, 1), start + 2 * MINUTE).unwrap().1.is_none());
        // The call sent again later does not open it again.
        feed(call, start + 3 * MINUTE, &mut watch);
        assert!(watch.quiet((0, 1), start + 4 * MINUTE).unwrap().1.is_none());
    }

    #[test]
    fn the_card_says_why_it_was_restarted() {
        let mut app = stuck_app();
        let lead = lead(&app.state.projects[0]).id;
        let start = Instant::now();
        app.watch.observe((0, WORKER), Some(1), true, start);
        let _ = app.check(0, lead, start + STUCK + Duration::from_secs(1));
        let worker = app.state.projects[0].agent(WORKER).unwrap();
        assert!(
            worker.activity.starts_with(RESTARTED_PREFIX),
            "{}",
            worker.activity
        );
        let mut worker = worker.clone();
        clear_quiet(&mut worker);
        assert!(worker.activity.is_empty());
    }

    #[test]
    fn the_quiet_text_goes_when_cpu_shows_life_or_the_cap_window_ends() {
        let mut watch = Watch::default();
        let start = Instant::now();
        let mut agent = lead(&demo());
        watch.observe((0, 1), Some(1), true, start);
        watch.tool((0, 1), 1, "t", true, start);
        watch.show_quiet((0, 1), &mut agent, start + 6 * MINUTE);
        assert_eq!(agent.activity, "Quiet for 6 min, tool still running");
        // No stream event, but the build uses CPU.
        watch.cpu((0, 1), 1, Duration::from_secs(1), start + 6 * MINUTE);
        watch.cpu((0, 1), 1, Duration::from_secs(9), start + 7 * MINUTE);
        watch.show_quiet((0, 1), &mut agent, start + 7 * MINUTE);
        assert!(agent.activity.is_empty(), "{}", agent.activity);

        // The cap text goes once the hour has passed.
        let mut watch = Watch::default();
        watch.observe((0, 1), Some(1), true, start);
        for n in 0..3 {
            watch.interrupted((0, 1), start + n * MINUTE);
        }
        watch.show_quiet((0, 1), &mut agent, start + 12 * MINUTE);
        assert_eq!(agent.activity, CAPPED_TEXT);
        watch.show_quiet((0, 1), &mut agent, start + 70 * MINUTE);
        assert_ne!(agent.activity, CAPPED_TEXT);
    }

    #[test]
    fn the_restart_reason_stays_through_later_checks_until_output_comes() {
        let mut app = stuck_app();
        let lead = lead(&app.state.projects[0]).id;
        let start = Instant::now();
        let later = start + STUCK + Duration::from_secs(1);
        app.watch.observe((0, WORKER), Some(1), true, start);
        let _ = app.check(0, lead, later);
        // The heartbeat looks again, twice.
        for n in 1..=2 {
            let mut worker = app.state.projects[0].agent(WORKER).unwrap().clone();
            app.watch
                .show_quiet((0, WORKER), &mut worker, later + n * MINUTE);
            assert!(
                worker.activity.starts_with(RESTARTED_PREFIX),
                "{}",
                worker.activity
            );
        }
        // The first stream event ends it.
        let mut worker = app.state.projects[0].agent(WORKER).unwrap().clone();
        clear_quiet(&mut worker);
        assert!(worker.activity.is_empty());
    }

    #[test]
    fn parallel_tool_calls_have_their_own_ids() {
        let calls = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_a","name":"Bash","input":{}},{"type":"tool_use","id":"toolu_b","name":"Bash","input":{}}]},"uuid":"m"}"#;
        let result_a = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"ok"}]},"uuid":"r"}"#;
        let rows = crate::stream::parse(calls);
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].id, rows[1].id);
        let mut watch = Watch::default();
        let start = Instant::now();
        watch.observe((0, 1), Some(1), true, start);
        for row in &rows {
            watch.tool((0, 1), 1, &row.id, true, start);
        }
        // One result closes only its own call: the other still runs.
        for row in crate::stream::parse(result_a) {
            watch.tool((0, 1), 1, &row.id, false, start + MINUTE);
        }
        assert!(watch.quiet((0, 1), start + 2 * MINUTE).unwrap().1.is_some());
    }

    #[test]
    fn a_stream_event_clears_the_quiet_text() {
        let mut agent = lead(&demo());
        agent.activity = "Quiet for 6 min, tool still running".to_owned();
        clear_quiet(&mut agent);
        assert!(agent.activity.is_empty());
        agent.activity = CAPPED_TEXT.to_owned();
        clear_quiet(&mut agent);
        assert!(agent.activity.is_empty());
        agent.activity = "Running cargo build".to_owned();
        clear_quiet(&mut agent);
        assert_eq!(agent.activity, "Running cargo build");
    }

    #[test]
    fn three_stuck_interrupts_an_hour_is_the_most() {
        let mut watch = Watch::default();
        let start = Instant::now();
        watch.observe((0, 1), Some(1), true, start);
        for n in 0..3 {
            assert!(watch.stuck((0, 1), start + (11 + n) * MINUTE));
            watch.interrupted((0, 1), start + (11 + n) * MINUTE);
        }
        let at = start + 15 * MINUTE;
        assert!(!watch.stuck((0, 1), at));
        assert_eq!(watch.quiet_text((0, 1), at).as_deref(), Some(CAPPED_TEXT));
        // After the hour it may be interrupted again.
        assert!(watch.stuck((0, 1), start + 75 * MINUTE));
    }

    #[test]
    fn no_events_and_no_open_tool_is_stuck() {
        let mut watch = Watch::default();
        let start = Instant::now();
        watch.observe((0, 1), Some(1), true, start);
        assert!(!watch.stuck((0, 1), start + 10 * MINUTE));
        assert!(watch.stuck((0, 1), start + 11 * MINUTE));
        // Any stream event in the last 10 minutes is a sign of life.
        watch.heard((0, 1), 1, start + 5 * MINUTE);
        assert!(!watch.stuck((0, 1), start + 11 * MINUTE));
        assert!(watch.stuck((0, 1), start + 16 * MINUTE));
        // No mail waiting: never stuck.
        watch.observe((0, 1), Some(1), false, start + 16 * MINUTE);
        assert!(!watch.stuck((0, 1), start + 16 * MINUTE));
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
        assert_eq!(watch.line(0), Some("Checked 12:31 · nothing stuck"));
        watch.wake((0, 1), &one("ask:2"), true, true);
        watch.write_line(0, "12:34");
        assert_eq!(watch.line(0), Some("Checked 12:34 · 1 to act on"));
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
        project.agent_mut(worker).unwrap().busy = true;
        let found = waiting(&project, &lead, |_| 5 * MINUTE, 5);
        assert!(found.iter().any(|f| f.key == format!("ask:{worker}")));
        assert!(found.iter().any(|f| f.key == format!("mail:{worker}")));
        // The orchestrator looks at leads, not at workers.
        let chief = project.chief().unwrap();
        let found = waiting(&project, chief, |_| Duration::ZERO, 3);
        assert!(found.is_empty(), "{found:?}");
    }

    const WORKER: u64 = 900;
    const CARD: u64 = 901;

    /// One lead and one idle worker whose card stopped without a PR.
    fn small() -> Project {
        let mut project = demo();
        project.mode = Mode::AskMe;
        let mut worker = lead(&project);
        worker.id = WORKER;
        worker.name = "worker:900".to_owned();
        worker.role = Role::Worker {
            repo: 0,
            card: CARD,
        };
        worker.transcript.clear();
        let mut chief = project.chief().unwrap().clone();
        let mut lead = lead(&project);
        for agent in [&mut chief, &mut lead] {
            agent.primed = true;
            agent.transcript.clear();
        }
        project.agents = vec![chief, lead, worker];
        let mut card = project.cards[0].clone();
        card.id = CARD;
        card.repo = 0;
        card.worker = WORKER;
        card.merged = false;
        card.needs_user = false;
        card.updated = 1000;
        card.pr = None;
        card.kind = Kind::NeedsYou;
        card.told.clear();
        project.cards = vec![card];
        project
    }

    fn pr(project: &mut Project, column: Kind, review: &str, failed: u32) {
        project.cards[0].kind = column;
        project.cards[0].pr = Some(crate::model::PrInfo {
            number: 7,
            branch: String::new(),
            state: "OPEN".to_owned(),
            review: review.to_owned(),
            mergeable: String::new(),
            checks_total: failed,
            checks_passed: 0,
            checks_failed: failed,
        });
    }

    fn stop(project: &mut Project, id: AgentId) {
        resume::user_stopped(project.agent_mut(id).unwrap());
    }

    #[test]
    fn wake_or_no_wake() {
        type Case = (&'static str, fn(&mut Project), bool);
        let cases: [Case; 18] = [
            ("user stopped the lead", |p| stop(p, p.agents[1].id), false),
            (
                "user wrote to the stopped lead since",
                |p| {
                    stop(p, p.agents[1].id);
                    resume::user_wrote(&mut p.agents[1]);
                },
                true,
            ),
            ("stopped early", |_| {}, true),
            ("too soon", |p| p.cards[0].updated = 1200, false),
            ("worker busy", |p| p.agents[2].busy = true, false),
            (
                "card waits for the user",
                |p| p.cards[0].needs_user = true,
                false,
            ),
            ("user stopped the worker", |p| stop(p, WORKER), false),
            (
                "user wrote to it since",
                |p| {
                    stop(p, WORKER);
                    resume::user_wrote(&mut p.agents[2]);
                },
                true,
            ),
            ("merged", |p| p.cards[0].merged = true, false),
            (
                "finished by report, then a failed turn",
                |p| p.cards[0].finished = Some(true),
                false,
            ),
            ("said done", |p| p.cards[0].done = true, false),
            (
                "events told the lead",
                |p| p.cards[0].told = vec!["x".to_owned()],
                false,
            ),
            (
                "waits for the user to merge",
                |p| pr(p, Kind::Ready, "APPROVED", 0),
                false,
            ),
            (
                "autopilot: lead merges",
                |p| {
                    p.mode = Mode::Autopilot;
                    pr(p, Kind::Ready, "APPROVED", 0);
                },
                true,
            ),
            (
                "waits for a human review",
                |p| pr(p, Kind::InReview, "REVIEW_REQUIRED", 0),
                false,
            ),
            (
                "autopilot: lead reviews",
                |p| {
                    p.mode = Mode::Autopilot;
                    pr(p, Kind::InReview, "REVIEW_REQUIRED", 0);
                },
                true,
            ),
            ("failing checks", |p| pr(p, Kind::NeedsYou, "", 1), true),
            (
                "closed PR",
                |p| {
                    pr(p, Kind::NeedsYou, "", 0);
                    p.cards[0].pr.as_mut().unwrap().state = "CLOSED".to_owned();
                },
                // Nobody works on it and the user is not asked: the lead is.
                true,
            ),
        ];
        for (name, change, wakes) in cases {
            let mut project = small();
            change(&mut project);
            let found = cards(&project, 0, 1000 + 300, 5);
            let lead = lead(&project);
            let mut watch = Watch::default();
            let wake = watch.wake((0, lead.id), &found, free(&lead), true);
            assert_eq!(wake, wakes, "{name}: {found:?}");
        }
    }

    #[test]
    fn a_closed_pr_is_told_to_the_lead_once() {
        let mut project = small();
        pr(&mut project, Kind::Working, "", 0);
        project.cards[0].pr.as_mut().unwrap().state = "CLOSED".to_owned();
        project.agents[2].error = "x".to_owned();
        let found = cards(&project, 0, 1000 + 300, 5);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].text.contains("closed without merging"));
        // The same key the next time: told once.
        assert_eq!(cards(&project, 0, 1000 + 900, 5)[0].key, found[0].key);
    }

    #[test]
    fn a_paused_worker_gets_no_idle_nudge() {
        let mut project = small();
        project.cards[0].kind = Kind::Working;
        project.agents[2].error = "limit".to_owned();
        project.agents[2].resume.paused_until = crate::model::now() + 3600;
        assert!(cards(&project, 0, 1000 + 300, 5).is_empty());
    }

    #[test]
    fn an_ended_card_is_not_chased() {
        let mut project = small();
        pr(&mut project, Kind::NeedsYou, "", 1);
        assert!(!cards(&project, 0, 1000 + 300, 5).is_empty());
        project.cards[0].marks.ended = Some(crate::card_tools::Ended {
            outcome: crate::card_tools::Outcome::Failed,
            summary: "x".to_owned(),
            column: 5,
            cancelled_issue: false,
        });
        assert!(cards(&project, 0, 1000 + 300, 5).is_empty());
    }

    #[test]
    fn a_check_starts_a_turn_only_when_there_is_something_to_do() {
        let mut app = crate::tests::test_app();
        // Demo mode: nothing is saved.
        app.demo = true;
        let mut quiet = small();
        quiet.cards.clear();
        // No free slot, so GitHub is not asked.
        quiet.max_running = 0;
        let lead = lead(&quiet).id;
        app.state.projects = vec![quiet];
        app.turns.clear();

        let _ = app.check(0, lead, Instant::now());
        assert!(app.turns.is_empty());
        assert!(app.watch.line(0).unwrap().ends_with("nothing stuck"));

        let mut busy = small();
        busy.max_running = 0;
        app.state.projects = vec![busy.clone()];
        stop(&mut app.state.projects[0], lead);
        let _ = app.check(0, lead, Instant::now());
        assert!(app.turns.is_empty(), "a stopped lead is left alone");

        app.state.projects = vec![busy];
        let _ = app.check(0, lead, Instant::now());
        assert!(app.turns.contains_key(&(0, lead)));
    }

    #[test]
    fn the_stuck_interrupt_is_not_a_stop_by_the_user() {
        let mut app = crate::tests::test_app();
        // Demo mode: nothing is saved.
        app.demo = true;
        let mut project = small();
        project.max_running = 1;
        let lead = lead(&project).id;
        let worker = project.agent_mut(WORKER).unwrap();
        worker.busy = true;
        worker.inbox.push_back("[from lead] news".to_owned());
        app.state.projects = vec![project];

        let start = Instant::now();
        app.watch.observe((0, WORKER), Some(1), true, start);
        let _ = app.check(0, lead, start + STUCK + Duration::from_secs(1));
        let worker = app.state.projects[0].agent(WORKER).unwrap();
        assert!(!worker.stopped_by_user);
        // So the mail is read in a new turn at once.
        assert!(worker.busy && worker.inbox.is_empty());
    }

    #[test]
    fn the_stuck_note_is_sent_once_and_a_user_stop_is_left_alone() {
        let mut app = crate::tests::test_app();
        app.demo = true;
        let mut project = small();
        project.max_running = 1;
        let lead = lead(&project).id;
        let worker = project.agent_mut(WORKER).unwrap();
        worker.busy = true;
        worker.inbox.push_back("[from lead] news".to_owned());
        app.state.projects = vec![project];

        let start = Instant::now();
        let later = start + STUCK + Duration::from_secs(1);
        app.watch.observe((0, WORKER), Some(1), true, start);
        let _ = app.check(0, lead, later);
        // The note went into the new turn's prompt; nothing is left to send.
        let worker = app.state.projects[0].agent(WORKER).unwrap();
        assert!(worker.notes.is_empty());
        assert!(worker.busy);
        // The watch forgot the old turn: a second check does not stop it again.
        let before = worker.transcript.len();
        let _ = app.check(0, lead, later + MINUTE);
        let worker = app.state.projects[0].agent(WORKER).unwrap();
        assert_eq!(worker.transcript.len(), before);

        // A user stop is never stuck-interrupted nor continued.
        let mut project = small();
        let worker = project.agent_mut(WORKER).unwrap();
        worker.busy = true;
        worker.inbox.push_back("[from lead] news".to_owned());
        stop(&mut project, WORKER);
        app.state.projects = vec![project];
        app.watch.observe((0, WORKER), Some(1), true, start);
        let _ = app.check(0, lead, later);
        let worker = app.state.projects[0].agent(WORKER).unwrap();
        assert!(worker.stopped_by_user);
        // Not interrupted, no note, no new turn.
        assert!(worker.notes.is_empty());
        assert_eq!(worker.inbox.len(), 1);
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
        // The task queue starts its own issues.
        project.queue.push(crate::queue::Item {
            repo,
            issue: 4,
            ..crate::queue::Item::default()
        });
        assert!(queued(&project, repo, &issues).is_none());
        project.queue.clear();
        // A cancelled task stays cancelled.
        let lead = project.lead_of(repo).unwrap().id;
        project.agent_mut(lead).unwrap().push(
            Who::System,
            "The user cancelled the task \"x\" (issue #4). Do not restart it.",
        );
        assert!(queued(&project, repo, &issues).is_none());
        project
            .agent_mut(lead)
            .unwrap()
            .push(Who::User, "do #4 again");
        assert!(queued(&project, repo, &issues).is_some());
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
        for column in Kind::ALL {
            let count = project
                .cards
                .iter()
                .filter(|c| c.repo == 0 && c.kind == column)
                .count();
            assert!(
                text.contains(&format!("{} {count}", column.title())),
                "{text}"
            );
        }
        assert!(text.contains("Free worker slots: 5"), "{text}");
        assert!(text.contains("Idle workers: worker:"), "{text}");
    }

    fn stuck_app() -> crate::App {
        let mut app = crate::tests::test_app();
        app.demo = true;
        let mut project = small();
        project.max_running = 1;
        let worker = project.agent_mut(WORKER).unwrap();
        worker.busy = true;
        worker.inbox.push_back("[from lead] news".to_owned());
        app.state.projects = vec![project];
        app
    }

    #[test]
    fn a_user_stop_right_after_the_stuck_interrupt_is_not_continued() {
        let mut app = stuck_app();
        let lead = lead(&app.state.projects[0]).id;
        let start = Instant::now();
        app.watch.observe((0, WORKER), Some(1), true, start);
        let _ = app.check(0, lead, start + STUCK + Duration::from_secs(1));
        assert!(app.state.projects[0].agent(WORKER).unwrap().busy);
        app.stop_by_user(0, WORKER);
        let _ = app.after_change(0);
        let worker = app.state.projects[0].agent(WORKER).unwrap();
        assert!(worker.stopped_by_user && !worker.busy);
        assert!(!app.turns.contains_key(&(0, WORKER)));
    }

    #[test]
    fn a_restart_after_the_interrupt_sends_the_note_once_and_the_stop_wins() {
        // The note was saved; the app restarts (a fresh watch) before it is sent.
        let note = stuck_note(false);
        let mut app = stuck_app();
        let worker = app.state.projects[0].agent_mut(WORKER).unwrap();
        worker.busy = false;
        worker.notes.push(note.clone());
        let _ = app.after_change(0);
        let worker = app.state.projects[0].agent(WORKER).unwrap();
        assert!(worker.busy && worker.notes.is_empty());
        let _ = app.after_change(0);
        assert!(
            app.state.projects[0]
                .agent(WORKER)
                .unwrap()
                .notes
                .is_empty()
        );

        // Stopped by the user before the restart: nothing is sent.
        let mut app = stuck_app();
        let worker = app.state.projects[0].agent_mut(WORKER).unwrap();
        worker.busy = false;
        worker.notes.push(note);
        stop(&mut app.state.projects[0], WORKER);
        let _ = app.after_change(0);
        let worker = app.state.projects[0].agent(WORKER).unwrap();
        assert!(!worker.busy && worker.notes.len() == 1);
    }
}
