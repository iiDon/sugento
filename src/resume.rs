//! Keeps agents going after a failed turn.
//!
//! One rule comes first: what the user stopped or cancelled stays stopped
//! until the user writes. Anything that starts a turn by itself must ask
//! [`may_start`].
//!
//! - A usage or rate limit pauses the agent. It keeps its mail and the turn is
//!   tried again after the reset time, or every 10 minutes. With no reset time
//!   it gives up after 6 retries and waits for the user.
//! - A watchdog starts an agent again when it has work but sat idle.
//! - A turn cut by the app closing is continued once at the next start.

use serde::{Deserialize, Serialize};

use crate::actions::Action;
use crate::events::{self, Event};
use crate::model::{Agent, AgentId, Project, Role, Who};
use crate::queue;

/// Time between tries when a limit gives no reset time.
const RETRY_EVERY: u64 = 600;
/// A little extra, so the retry does not arrive just before the reset.
const GRACE: u64 = 60;
/// The quiet minutes of a new project, in seconds; tests step by this.
#[cfg(test)]
const IDLE_LIMIT: u64 = 600;
/// The quiet minutes of a new project.
pub fn default_quiet_minutes() -> u32 {
    10
}
/// The least and most the setting for quiet minutes can be.
pub const MIN_QUIET: u32 = 1;
pub const MAX_QUIET: u32 = 120;
/// How often a quiet worker is reminded of its task before it is left alone.
const MAX_NUDGES: u32 = 3;
/// How often a limit with no reset time is retried.
const MAX_TRIES: u32 = 6;
/// `paused_until` of an agent that gave up: held until the user writes to it.
const HELD: u64 = u64::MAX;
const GAVE_UP: &str = "Failed: limit";

const CUT: &str = "Turn was interrupted by a restart";
const CONTINUE: &str = "[from system] The app was restarted in the middle of your turn. \
                        Continue where you left off.";

/// The "continue" message of a turn that was cut in `thread`: the chat of a
/// card thread is the one that carries on.
pub fn continue_text(thread: crate::model::Thread) -> String {
    match thread {
        crate::model::Thread::Card(card) => format!("{CONTINUE} (card #{card})"),
        _ => CONTINUE.to_owned(),
    }
}

/// The thread a "continue" message is for; None if it is not one.
pub fn continue_thread(text: &str) -> Option<crate::model::Thread> {
    let rest = text.strip_prefix(CONTINUE)?;
    if rest.is_empty() {
        return Some(crate::model::Thread::General);
    }
    let card = rest.strip_prefix(" (card #")?.strip_suffix(')')?;
    Some(
        card.parse()
            .map_or(crate::model::Thread::General, crate::model::Thread::Card),
    )
}

const NUDGE: &str = "Your task is not finished and you have been idle for a while. \
                     Carry on. If it is already finished, say so with `done`.";

/// What is remembered about one agent.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Resume {
    /// Unix seconds of the next try after a limit; 0 when not paused.
    pub paused_until: u64,
    /// The last turn failed.
    pub failed: bool,
    /// Reminders sent since the user last wrote to this agent.
    pub nudges: u32,
    /// Quiet after every reminder: its lead was told once. Ends when it
    /// starts a turn or the user writes. Never starts anything itself.
    pub lost: bool,
    /// Its lead was told it is lost. Only the user writing to it, or the
    /// card moving on (pull request, finished), clears this, so the lead
    /// hears of it once per episode.
    pub told: bool,
    /// How far a lost worker was passed up after its lead: 0 nothing more,
    /// 1 the orchestrator was told, 2 the user was shown. Each step is taken
    /// once per episode; it ends where `told` does.
    pub escalated: u8,
    /// Unix seconds of the last step up (the lead told, then each level).
    pub told_at: u64,
    /// Limits in a row that gave no reset time.
    pub tries: u32,
    /// Paused by a limit and no turn has gone well since.
    pub limited: bool,
    /// Turns cut by the app closing since one last went well.
    pub restarts: u32,
    /// The turn that runs is the automatic resend of an empty resumed turn.
    /// Never saved; only a Finished event clears it.
    #[serde(skip)]
    pub resent: bool,
    /// Since when the watchdog has seen it idle; 0 when it is not.
    #[serde(skip)]
    idle_since: u64,
    /// The notes and messages of the turn that is running.
    #[serde(skip)]
    sent: (Vec<String>, Vec<String>),
}

/// May a turn be started for this agent without the user asking for it?
pub fn may_start(agent: &Agent) -> bool {
    may_start_at(agent, crate::model::now())
}

fn may_start_at(agent: &Agent, now: u64) -> bool {
    !agent.stopped_by_user && agent.resume.paused_until <= now
}

/// The user pressed Stop or cancelled the task.
pub fn user_stopped(agent: &mut Agent) {
    agent.stopped_by_user = true;
    agent.resume.paused_until = 0;
    agent.resume.lost = false;
}

/// The user wrote to the agent: the only thing that lifts a stop. A pause
/// ends too, so the message is tried right away.
pub fn user_wrote(agent: &mut Agent) {
    agent.stopped_by_user = false;
    agent.resume.paused_until = 0;
    agent.resume.nudges = 0;
    agent.resume.lost = false;
    agent.resume.told = false;
    agent.resume.escalated = 0;
    agent.resume.told_at = 0;
    agent.resume.tries = 0;
    agent.resume.restarts = 0;
    agent.resume.resent = false;
}

/// Puts the messages of the turn that just ended back, so the next turn sends
/// the same prompt again. Once per message, and only where an automatic start
/// is allowed. Never sets or clears the user's stop.
pub fn resend(project: &mut Project, id: AgentId) -> bool {
    let Some(agent) = project.agent_mut(id) else {
        return false;
    };
    if agent.resume.resent || !may_start(agent) {
        return false;
    }
    let (notes, mail) = std::mem::take(&mut agent.resume.sent);
    if notes.is_empty() && mail.is_empty() {
        return false;
    }
    agent.notes.splice(0..0, notes);
    for message in mail.into_iter().rev() {
        agent.inbox.push_front(message);
    }
    agent.resume.resent = true;
    true
}

/// A usage or rate limit, with the reset time if the text gives one.
#[derive(Debug, PartialEq, Eq)]
pub struct Limit {
    pub reset: Option<u64>,
}

/// Reads the error of a turn. `offset` is the local time zone in seconds.
pub fn limit(text: &str, failed: bool, now: u64, offset: i64) -> Option<Limit> {
    if !failed {
        return None;
    }
    let text = text.to_lowercase();
    let has = |phrase: &str| text.contains(phrase);
    const PHRASES: [&str; 8] = [
        "usage limit",
        "rate limit",
        "rate_limit",
        "too many requests",
        "resource_exhausted",
        "quota exceeded for",
        "exceeded your current quota",
        "quota will reset",
    ];
    // "5-hour limit reached ∙ resets 3am", "hit your limit · resets 3pm"
    let resets = (has("limit reached") || (has("hit your") && has("limit"))) && has("reset");
    let found = resets || PHRASES.into_iter().any(has) || status_429(&text);
    found.then(|| Limit {
        reset: reset_time(&text, now, offset),
    })
}

/// Is 429 given as an HTTP status? A bare number may be a line or a size.
fn status_429(text: &str) -> bool {
    const BEFORE: [&str; 6] = [
        "error: ",
        "status ",
        "status: ",
        "status code ",
        "http ",
        "code\": ",
    ];
    BEFORE.iter().any(|before| {
        text.match_indices(&format!("{before}429"))
            .any(|(at, found)| {
                let next = text[at + found.len()..].chars().next();
                !next.is_some_and(|c| c.is_ascii_alphanumeric())
            })
    })
}

/// Finds when the limit ends, in Unix seconds. `text` is lower case.
fn reset_time(text: &str, now: u64, offset: i64) -> Option<u64> {
    // "claude ai usage limit reached|1736000000"
    if let Some((_, rest)) = text.split_once('|') {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if digits.len() == 10 {
            return digits.parse().ok();
        }
    }
    // "try again in 3 hours 42 minutes", "reset after 4h32m10s"
    const AFTER: [&str; 6] = [
        "try again in",
        "retry in",
        "retry after",
        "retry-after:",
        "reset after",
        "resets in",
    ];
    for phrase in AFTER {
        if let Some((_, rest)) = text.split_once(phrase)
            && let Some(seconds) = duration(rest)
        {
            return Some(now + seconds);
        }
    }
    // "resets 3pm", "resets at 7:30pm (Asia/Riyadh)"
    let (_, rest) = text.split_once("reset")?;
    let wanted = clock(rest)?;
    let today = (now as i64 + offset).rem_euclid(86_400);
    let mut wait = wanted as i64 - today;
    // A time that has only just passed means "now", not "tomorrow".
    if wait < -300 {
        wait += 86_400;
    }
    Some((now as i64 + wait.max(0)) as u64)
}

/// Reads "3 hours 42 minutes" or "4h32m10s" as seconds.
fn duration(text: &str) -> Option<u64> {
    let mut rest = text;
    let mut total = 0.0;
    let mut found = false;
    loop {
        rest = rest.trim_start_matches([' ', ',']);
        rest = rest.strip_prefix("and ").unwrap_or(rest);
        let end = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(rest.len());
        let Ok(number) = rest[..end].trim_end_matches('.').parse::<f64>() else {
            break;
        };
        rest = rest[end..].trim_start();
        let end = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let unit = match &rest[..end] {
            "d" | "day" | "days" => 86_400.0,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
            "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
            // A bare number, as in "retry-after: 60", is seconds.
            "" | "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
            "ms" => 0.001,
            _ => break,
        };
        total += number * unit;
        found = true;
        rest = &rest[end..];
    }
    found.then_some(f64::ceil(total) as u64)
}

/// The first clock time near the start of `text` ("3pm", "15:00"), as seconds
/// after midnight.
fn clock(text: &str) -> Option<u32> {
    let bytes: Vec<u8> = text.bytes().take(48).collect();
    let digit = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    let mut i = 0;
    while i < bytes.len() {
        if !digit(i) {
            i += 1;
            continue;
        }
        let start = i;
        while digit(i) {
            i += 1;
        }
        if i - start > 2 {
            continue;
        }
        let mut hour: u32 = text[start..i].parse().ok()?;
        let mut minute = 0;
        let mut colon = false;
        if bytes.get(i) == Some(&b':') && digit(i + 1) && digit(i + 2) {
            minute = text[i + 1..i + 3].parse().ok()?;
            colon = true;
            i += 3;
        }
        let after = text[i..].trim_start();
        let pm = after.starts_with("pm");
        let am = after.starts_with("am");
        if am || pm {
            hour = hour % 12 + if pm { 12 } else { 0 };
        }
        if (colon || am || pm) && hour < 24 && minute < 60 {
            return Some(hour * 3600 + minute * 60);
        }
    }
    None
}

/// When to try the turn again.
pub fn retry_at(reset: Option<u64>, now: u64) -> u64 {
    match reset {
        // A week is the longest limit; anything later was misread.
        Some(time) if time > now => (time + GRACE).min(now + 8 * 86_400),
        _ => now + RETRY_EVERY,
    }
}

/// The watchdog: should an agent that has work be started now? `idle_since`
/// is kept up to date.
pub fn should_start(
    has_work: bool,
    busy: bool,
    idle_since: &mut u64,
    now: u64,
    limit: u64,
) -> bool {
    if busy || !has_work {
        *idle_since = 0;
        return false;
    }
    if *idle_since == 0 {
        *idle_since = now;
    }
    let due = now.saturating_sub(*idle_since) >= limit;
    if due {
        *idle_since = now;
    }
    due
}

fn paused_text(until: u64, offset: i64) -> String {
    if until == HELD {
        return GAVE_UP.to_owned();
    }
    let day = (until as i64 + offset).rem_euclid(86_400);
    format!(
        "Paused: limit, resumes at {:02}:{:02}",
        day / 3600,
        day % 3600 / 60
    )
}

/// A turn is starting with these notes and messages. After a failed turn the
/// agent and its card no longer wait for the user.
pub fn started(project: &mut Project, id: AgentId, notes: &[String], mail: &[String]) {
    let Some(agent) = project.agent_mut(id) else {
        return;
    };
    agent.resume.sent = (notes.to_vec(), mail.to_vec());
    agent.resume.paused_until = 0;
    agent.resume.lost = false;
    if std::mem::take(&mut agent.resume.failed) {
        agent.needs_user = false;
        for card in project.cards.iter_mut().filter(|c| c.worker == id) {
            card.needs_user = false;
        }
    }
}

/// A turn went well. After a limit, the lead and orchestrator hear of it.
pub fn succeeded(project: &mut Project, id: AgentId) {
    let Some(agent) = project.agent_mut(id) else {
        return;
    };
    agent.reading.clear();
    agent.resume.tries = 0;
    agent.resume.restarts = 0;
    if std::mem::take(&mut agent.resume.limited) {
        report(project, id, |worker| Event::Resumed { worker });
    }
}

/// Tells about a worker's card. Other agents have no card and no event.
fn report(project: &mut Project, id: AgentId, event: fn(String) -> Event) {
    let Some(agent) = project.agent(id) else {
        return;
    };
    if let Role::Worker { card, .. } = agent.role {
        let event = event(agent.name.clone());
        events::tell(project, card, &event);
    }
}

/// A turn failed. True when it was a limit: the agent keeps its mail and the
/// turn is to be run again, so nothing it asked for may be done now.
pub fn failed(project: &mut Project, id: AgentId, error: &str) -> bool {
    pause(project, id, error, crate::model::now(), local_offset())
}

fn pause(project: &mut Project, id: AgentId, error: &str, now: u64, offset: i64) -> bool {
    let Some(agent) = project.agent_mut(id) else {
        return false;
    };
    agent.resume.failed = true;
    let Some(found) = limit(error, true, now, offset) else {
        // Told again with the next turn; it starts none by itself.
        agent.notes.append(&mut agent.reading);
        return false;
    };
    if found.reset.is_some_and(|time| time > now) {
        agent.resume.tries = 0;
    } else {
        agent.resume.tries += 1;
    }
    let gave_up = agent.resume.tries > MAX_TRIES;
    let until = if gave_up {
        HELD
    } else {
        retry_at(found.reset, now)
    };
    agent.resume.paused_until = until;
    agent.resume.limited = true;
    let (notes, mail) = std::mem::take(&mut agent.resume.sent);
    agent.notes.splice(0..0, notes);
    let read = std::mem::take(&mut agent.reading);
    for message in mail.into_iter().chain(read).rev() {
        agent.inbox.push_front(message);
    }
    agent.activity = paused_text(until, offset);
    let mut line = format!("{}\n{error}", agent.activity);
    agent.needs_user |= gave_up;
    if gave_up {
        line = format!("{line}\nStill limited after {MAX_TRIES} retries. Write to try again.");
    }
    agent.push(Who::System, line);
    if gave_up {
        for card in project.cards.iter_mut().filter(|c| c.worker == id) {
            card.needs_user = true;
            card.needs_label = GAVE_UP.to_owned();
        }
    }
    report(project, id, |worker| Event::Paused { worker });
    true
}

/// Notes every turn the app closing cut, and puts "continue" in the inbox of
/// the agents that may carry on. The usual limits then decide when each one
/// starts. True when there was a cut turn.
fn cut_turns(project: &mut Project) -> bool {
    let cut: Vec<AgentId> = project
        .agents
        .iter()
        .filter(|a| a.in_flight)
        .map(|a| a.id)
        .collect();
    for &id in &cut {
        continue_cut(project, id);
    }
    !cut.is_empty()
}

fn continue_cut(project: &mut Project, id: AgentId) {
    let Some(agent) = project.agent_mut(id) else {
        return;
    };
    agent.in_flight = false;
    // Refresh the card after an interruption. A persisted block proves
    // the chat received its prompt, so keep the shared brief baseline
    // for recovery of the block and the next message.
    if let crate::model::Thread::Card(card) = agent.cut_thread
        && let Some(chat) = agent.chats.get_mut(&card)
    {
        if agent.outbox.waiting().next().is_some() {
            chat.told.board.clear();
        } else {
            chat.told = Default::default();
        }
    }
    // What it read with `check_mail` is waiting again.
    for message in std::mem::take(&mut agent.reading).into_iter().rev() {
        agent.inbox.push_front(message);
    }
    agent.push(Who::System, CUT);
    // The turn may have said its last word before the app closed. Such
    // actions are still waiting and are carried out right after this.
    let over = agent.outbox.waiting().any(|action| {
        matches!(
            action,
            Action::Done { .. } | Action::Report { .. } | Action::AskUser { .. }
        )
    });

    let Some(agent) = project.agent(id) else {
        return;
    };
    // A user's Stop or Cancel always wins.
    if over || !may_start(agent) || project.archived(agent) {
        return;
    }
    let card = match agent.role {
        Role::Worker { card, .. } => Some(card),
        _ => None,
    };
    let rests = project
        .cards
        .iter()
        .any(|c| Some(c.id) == card && (c.is_finished() || c.merged || c.closed));
    if rests {
        return;
    }
    // The breaker of the task, if it is queued, and the agent's own count.
    let was_broken = card.is_some_and(|card| queue::broken_card(project, card));
    let opened = !was_broken && card.is_some_and(|card| queue::count_restart(project, card));
    let Some(agent) = project.agent_mut(id) else {
        return;
    };
    agent.resume.restarts += 1;
    if was_broken || opened || agent.resume.restarts >= queue::MAX_FAILURES {
        give_up(project, id);
        return;
    }
    // Once is enough, also when the app closed again before it was read.
    let sent = agent.unsent.as_ref().map(|(_, mail)| mail);
    let waits = agent.inbox.iter().chain(sent.into_iter().flatten());
    let text = continue_text(agent.cut_thread);
    if !waits.into_iter().any(|m| *m == text) {
        agent.inbox.push_back(text);
    }
}

/// Too many cut turns: nothing starts by itself, and the lead hears of it.
fn give_up(project: &mut Project, id: AgentId) {
    let lead = project.parent_of(id);
    let broken = project
        .cards
        .iter()
        .find(|c| c.worker == id && queue::broken_card(project, c.id))
        .map(|c| c.id);
    let Some(agent) = project.agent_mut(id) else {
        return;
    };
    // Waiting mail is kept for the next turn, but starts none.
    let (notes, mail) = agent.unsent.take().unwrap_or_default();
    agent.notes.extend(notes.into_iter().chain(mail));
    agent.notes.extend(agent.inbox.drain(..));
    agent.resume.nudges = MAX_NUDGES;
    if let Some(card) = broken {
        queue::report_breaker(project, card);
        return;
    }
    agent.error = "Its turn was cut by restarts too often, so it is not continued. \
                   Press Retry to try once more."
        .to_owned();
    let text = format!(
        "{}'s turn was cut by restarts too often. It is not continued until the user retries it.",
        agent.name
    );
    if let Some(lead) = lead {
        project.deliver(lead, "system", &text);
    }
}

/// Ends pauses that are over and runs the watchdog. True when some agent
/// should get a turn.
fn tick(project: &mut Project, now: u64, offset: i64) -> bool {
    let mut start = false;
    let mut relabel = false;
    let mut nudge = Vec::new();
    let mut lose = Vec::new();
    let mut up = Vec::new();
    let limit = u64::from(project.quiet_minutes.clamp(MIN_QUIET, MAX_QUIET)) * 60;
    let archived: Vec<_> = project
        .agents
        .iter()
        .filter(|a| project.archived(a))
        .map(|a| a.id)
        .collect();
    for agent in project
        .agents
        .iter_mut()
        .filter(|a| !archived.contains(&a.id))
    {
        let until = agent.resume.paused_until;
        if !may_start_at(agent, now) {
            agent.resume.idle_since = 0;
            // The text is not saved, so bring it back after a restart.
            if until > now && agent.activity.is_empty() {
                agent.activity = paused_text(until, offset);
                relabel = true;
            }
            continue;
        }
        // The pause is over.
        if until > 0 && !agent.busy {
            agent.resume.idle_since = 0;
            agent.resume.paused_until = 0;
            agent.activity.clear();
            (start, relabel) = (true, true);
            continue;
        }
        let unfinished = matches!(agent.role, Role::Worker { .. })
            && project.cards.iter().any(|card| {
                card.worker == agent.id
                    && !card.is_finished()
                    && !card.merged
                    && card.pr.is_none()
                    // Never push on a worker that asked the user something.
                    && (!card.needs_user || agent.resume.failed)
            });
        // The card moved on: the next quiet spell is a new episode.
        if !unfinished {
            agent.resume.lost = false;
            agent.resume.told = false;
            agent.resume.escalated = 0;
            agent.resume.told_at = 0;
        }
        // Lost and told, and nobody answered for another quiet spell: pass it
        // up one level. Nothing is started; a stopped agent never gets here.
        if agent.resume.lost && agent.resume.told && agent.resume.escalated < 2 {
            // Saved before the time was kept: the spell starts now.
            if agent.resume.told_at == 0 {
                agent.resume.told_at = now;
            }
            let since = agent.resume.told_at;
            if !agent.busy && unfinished && now.saturating_sub(since) >= limit {
                // Somebody wrote to the worker or moved its card since the
                // last level was told: it is not silent, so the spell starts
                // over and nobody new is told.
                let acted = agent
                    .transcript
                    .iter()
                    .any(|e| matches!(e.who, Who::From(_)) && e.at > since)
                    || project.cards.iter().any(|card| {
                        card.worker == agent.id
                            && card.marks.history.last().is_some_and(|e| e.at > since)
                    });
                agent.resume.told_at = now;
                if !acted {
                    agent.resume.escalated += 1;
                    up.push((agent.id, agent.resume.escalated));
                }
                relabel = true;
                continue;
            }
        }
        let spent = agent.resume.nudges >= MAX_NUDGES;
        // Every reminder went unanswered: one more quiet spell and it is
        // lost. An agent that gave up (it has an error) already told its lead.
        let losing = agent.ready
            && unfinished
            && spent
            && !agent.resume.told
            && agent.inbox.is_empty()
            && agent.error.is_empty();
        let has_work = agent.ready && (!agent.inbox.is_empty() || (unfinished && !spent));
        if should_start(
            has_work || losing,
            agent.busy,
            &mut agent.resume.idle_since,
            now,
            limit,
        ) {
            if losing && !has_work {
                // Nothing is started: only the card and the lead are told.
                agent.resume.lost = true;
                agent.resume.told = true;
                agent.resume.escalated = 0;
                agent.resume.told_at = now;
                lose.push(agent.id);
                relabel = true;
                continue;
            }
            start = true;
            if agent.inbox.is_empty() {
                agent.resume.nudges += 1;
                nudge.push(agent.id);
            }
        }
    }
    for id in nudge {
        project.deliver(id, "system", NUDGE);
    }
    for id in lose {
        let Some(lead) = project.parent_of(id) else {
            continue;
        };
        let name = project
            .agent(id)
            .map_or_else(String::new, |a| a.name.clone());
        let text = format!(
            "{name} did not answer {MAX_NUDGES} reminders and is marked lost. \
             It is not reminded again. Look at its card, then write to it, \
             or take the task over."
        );
        project.deliver(lead, "system", &text);
    }
    for (id, level) in up {
        let name = project
            .agent(id)
            .map_or_else(String::new, |a| a.name.clone());
        if level == 1 {
            let Some(chief) = project.chief().map(|a| a.id) else {
                continue;
            };
            let text = format!(
                "{name} is lost and its team lead did not act for {} minutes. \
                 It is not reminded again. Look at its card, then write to it, \
                 or take the task over.",
                limit / 60
            );
            project.deliver(chief, "system", &text);
        } else if let Some(chief) = project.chief().map(|a| a.id)
            && let Some(chief) = project.agent_mut(chief)
        {
            // No turn is started: this is only a line in General.
            chief.push(
                Who::System,
                format!(
                    "{name} is lost and nobody has acted for {} minutes. \
                     Look at its card, then write to it or take the task over.",
                    limit / 60
                ),
            );
        }
    }
    if relabel {
        project.refresh_cards();
    }
    start
}

impl crate::App {
    /// Called once at the start: continues what was cut when the app closed,
    /// then finishes the rest of it (`recover`).
    pub(crate) fn restart_cut_turns(&mut self) -> iced::Task<crate::Message> {
        let cut: Vec<usize> = (0..self.state.projects.len())
            .filter(|&pi| cut_turns(&mut self.state.projects[pi]))
            .collect();
        let mut tasks = vec![self.recover()];
        for pi in cut {
            tasks.push(self.after_change(pi));
        }
        iced::Task::batch(tasks)
    }

    /// Called from the app's tick.
    pub(crate) fn resume_tick(&mut self) -> iced::Task<crate::Message> {
        let (now, offset) = (crate::model::now(), local_offset());
        let mut tasks = Vec::new();
        for pi in 0..self.state.projects.len() {
            if tick(&mut self.state.projects[pi], now, offset) {
                tasks.push(self.after_change(pi));
            }
        }
        iced::Task::batch(tasks)
    }
}

/// The local time zone, in seconds east of UTC.
#[cfg(windows)]
pub(crate) fn local_offset() -> i64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Fills year, month, weekday, day, hour, minute, second, millisecond.
        fn GetLocalTime(time: *mut [u16; 8]);
    }
    let mut time = [0u16; 8];
    // SAFETY: `time` has the size and layout of a Windows SYSTEMTIME.
    unsafe { GetLocalTime(&mut time) };
    let local = i64::from(time[4]) * 60 + i64::from(time[5]);
    let utc = (crate::model::now() % 86_400 / 60) as i64;
    // Zones run from -12 to +14 hours, in steps of 15 minutes.
    let minutes = (local - utc + 720).rem_euclid(1440) - 720;
    (minutes + 7).div_euclid(15) * 15 * 60
}

/// The local time zone, in seconds east of UTC.
#[cfg(not(windows))]
pub(crate) fn local_offset() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        let out = std::process::Command::new("date").arg("+%z").output();
        let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        // "+0330" is 3 hours 30 minutes.
        let value: i64 = text.ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
        (value / 100 * 60 + value % 100) * 60
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Midnight UTC, so clock times are easy to read.
    const NOW: u64 = 1_800_000_000 - 1_800_000_000 % 86_400;

    fn reset_of(text: &str) -> Option<u64> {
        limit(text, true, NOW, 0).expect(text).reset
    }

    #[test]
    fn limits_are_told_apart_from_other_errors() {
        for text in [
            "Claude AI usage limit reached|1800003600",
            "You've hit your limit · resets 3pm (Europe/London)",
            "5-hour limit reached ∙ resets 3am",
            "API Error: 429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\"}}",
            "You've hit your usage limit. Upgrade to Pro or try again in 3 hours 42 minutes.",
            "Quota exceeded for quota metric 'Gemini 2.5 Pro Requests'",
            "[429] RESOURCE_EXHAUSTED",
            "unexpected status 429 Too Many Requests",
            "request failed with HTTP 429",
        ] {
            assert!(limit(text, true, NOW, 0).is_some(), "{text}");
            assert_eq!(limit(text, false, NOW, 0), None, "no failure: {text}");
        }
        for text in [
            "Could not start `claude`: program not found",
            "Context limit reached",
            "error at byte 14290",
            "Disk quota exceeded",
            "error: file limit reached",
            "src/main.rs: line 429",
            "http 4290",
            "the quota table is missing",
            "the token resets at 3pm",
            "The agent's tool stopped with an error.",
        ] {
            assert_eq!(limit(text, true, NOW, 0), None, "{text}");
        }
    }

    #[test]
    fn the_reset_time_is_read_from_the_text() {
        assert_eq!(
            reset_of("Claude AI usage limit reached|1800003600"),
            Some(1_800_003_600)
        );
        assert_eq!(reset_of("limit reached ∙ resets 3am"), Some(NOW + 3 * 3600));
        assert_eq!(
            reset_of("You've hit your session limit · resets 7:30pm (Asia/Riyadh)"),
            Some(NOW + 19 * 3600 + 1800)
        );
        assert_eq!(
            reset_of("usage limit, resets Oct 6 at 15:00"),
            Some(NOW + 15 * 3600)
        );
        assert_eq!(
            reset_of("usage limit. try again in 2 days 3 hours 5 minutes."),
            Some(NOW + 2 * 86_400 + 3 * 3600 + 300)
        );
        assert_eq!(
            reset_of("Your quota will reset after 4h32m10s."),
            Some(NOW + 4 * 3600 + 32 * 60 + 10)
        );
        assert_eq!(reset_of("HTTP 429 retry-after: 60"), Some(NOW + 60));
        assert_eq!(reset_of("rate limit exceeded"), None);
        // 3pm in a zone three hours ahead of UTC is 12:00 UTC.
        let found = limit("usage limit, resets at 3pm", true, NOW, 3 * 3600);
        assert_eq!(found.unwrap().reset, Some(NOW + 12 * 3600));
        // Just passed means now; long passed means tomorrow.
        let later = NOW + 3 * 3600 + 30;
        let found = limit("usage limit, resets 3am", true, later, 0);
        assert_eq!(found.unwrap().reset, Some(later));
        let found = limit("usage limit, resets 1am", true, later, 0);
        assert_eq!(found.unwrap().reset, Some(NOW + 25 * 3600));
    }

    #[test]
    fn a_retry_waits_for_the_reset_or_ten_minutes() {
        assert_eq!(retry_at(Some(NOW + 3600), NOW), NOW + 3600 + GRACE);
        assert_eq!(retry_at(None, NOW), NOW + 600);
        assert_eq!(retry_at(Some(NOW - 5), NOW), NOW + 600);
        assert_eq!(retry_at(Some(NOW + 90 * 86_400), NOW), NOW + 8 * 86_400);
        assert_eq!(
            paused_text(NOW + 3660, 3 * 3600),
            paused_text(NOW + 14_460, 0)
        );
    }

    #[test]
    fn the_watchdog_starts_after_ten_idle_minutes() {
        let mut since = 0;
        assert!(!should_start(true, false, &mut since, NOW, IDLE_LIMIT));
        assert!(!should_start(
            true,
            false,
            &mut since,
            NOW + 599,
            IDLE_LIMIT
        ));
        assert!(should_start(true, false, &mut since, NOW + 600, IDLE_LIMIT));
        // It then waits another ten minutes.
        assert!(!should_start(
            true,
            false,
            &mut since,
            NOW + 601,
            IDLE_LIMIT
        ));
        // Being busy or having no work starts the count over.
        assert!(!should_start(
            true,
            true,
            &mut since,
            NOW + 5000,
            IDLE_LIMIT
        ));
        assert_eq!(since, 0);
        assert!(!should_start(
            false,
            false,
            &mut since,
            NOW + 9000,
            IDLE_LIMIT
        ));
        assert_eq!(since, 0);
    }

    /// The demo's first worker, in the middle of a turn.
    fn working() -> (Project, AgentId, u64) {
        let mut project = crate::demo::state().projects.remove(0);
        // The demo shows a paused agent; these tests start with none.
        project
            .agents
            .iter_mut()
            .for_each(|a| a.resume = Default::default());
        let (id, card) = project
            .cards
            .iter()
            .find(|c| c.pr.is_none() && !c.needs_user)
            .map(|c| (c.worker, c.id))
            .unwrap();
        project.agent_mut(id).unwrap().busy = false;
        project.agent_mut(id).unwrap().inbox.clear();
        started(&mut project, id, &[], &["[from lead] task".to_owned()]);
        (project, id, card)
    }

    #[test]
    fn a_finished_worker_is_never_nudged() {
        // How the card finished, and the nudges an idle worker then gets.
        let cases: [(fn(&mut crate::model::Card), u32); 3] = [
            (|c| c.finished = Some(false), 1),
            (|c| c.finished = Some(true), 0),
            (|c| c.done = true, 0),
        ];
        for (finish, nudges) in cases {
            let (mut project, id, card) = working();
            let agent = project.agent_mut(id).unwrap();
            agent.ready = true;
            agent.inbox.clear();
            finish(project.cards.iter_mut().find(|c| c.id == card).unwrap());
            tick(&mut project, NOW, 0);
            tick(&mut project, NOW + IDLE_LIMIT, 0);
            let agent = project.agent(id).unwrap();
            assert_eq!(agent.resume.nudges, nudges);
            assert_eq!(agent.inbox.len(), nudges as usize);
        }
    }

    fn needs_user(project: &Project, id: AgentId, card: u64) -> (bool, bool) {
        let card = project.cards.iter().find(|c| c.id == card).unwrap();
        (project.agent(id).unwrap().needs_user, card.needs_user)
    }

    #[test]
    fn a_limit_keeps_the_mail_and_retries() {
        let (mut project, id, card) = working();
        assert!(pause(&mut project, id, "usage limit reached", NOW, 0));
        let agent = project.agent(id).unwrap();
        assert_eq!(agent.inbox, ["[from lead] task"]);
        assert_eq!(agent.activity, "Paused: limit, resumes at 00:10");
        assert_eq!(needs_user(&project, id, card), (false, false));

        tick(&mut project, NOW + 599, 0);
        assert_eq!(project.agent(id).unwrap().resume.paused_until, NOW + 600);
        assert!(tick(&mut project, NOW + 600, 0));
        assert_eq!(project.agent(id).unwrap().resume.paused_until, 0);
    }

    /// Through the app itself. The tasks are dropped, so no tool is started.
    #[test]
    fn a_turn_that_hits_a_limit_is_not_restarted_at_once() {
        use crate::runner::RunEvent;

        let mut app = crate::tests::test_app();
        // Demo mode: nothing is saved.
        app.demo = true;
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let id = app.state.projects[0].chief().unwrap().id;
        app.state.projects[0].agent_mut(id).unwrap().busy = false;
        app.state.projects[0].agent_mut(id).unwrap().inbox.clear();

        let _ = app.answer(id, "go");
        let number = app.turns[&(0, id)].number;
        // The tool has the prompt, then runs into the limit.
        let _ = app.on_run(0, id, number, RunEvent::Session("s".to_owned()));
        // It had already asked for the user, which the retry will do again.
        let asked = "```sugento\n[{\"do\":\"ask_user\",\"text\":\"Which one?\"}]\n```";
        let _ = app.on_run(0, id, number, RunEvent::Text(asked.to_owned()));
        let error = Some("Claude AI usage limit reached".to_owned());
        let _ = app.on_run(0, id, number, RunEvent::Finished { error });
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(!agent.busy && !agent.needs_user);
        assert_eq!(agent.inbox, ["[from user] go"]);
        assert!(agent.activity.starts_with("Paused: limit, resumes at "));

        // The pause holds, even when the app looks for agents with mail.
        let _ = app.after_change(0);
        assert!(!app.state.projects[0].agent(id).unwrap().busy);

        // Writing to the agent tries again right away.
        let _ = app.answer(id, "now");
        assert!(app.state.projects[0].agent(id).unwrap().busy);
    }

    #[test]
    fn a_limit_with_no_reset_time_is_given_up_after_six_retries() {
        let (mut project, id, card) = working();
        let mail = ["[from lead] task".to_owned()];
        let mut now = NOW;
        for _ in 0..MAX_TRIES {
            assert!(pause(&mut project, id, "rate limit", now, 0));
            now += RETRY_EVERY;
            assert!(tick(&mut project, now, 0));
            project.agent_mut(id).unwrap().inbox.clear();
            started(&mut project, id, &[], &mail);
        }
        assert!(pause(&mut project, id, "rate limit", now, 0));
        let agent = project.agent(id).unwrap();
        assert!(!may_start(agent));
        assert_eq!(agent.activity, GAVE_UP);
        assert_eq!(agent.inbox, mail);
        assert_eq!(needs_user(&project, id, card), (true, true));
        tick(&mut project, now + 30 * 86_400, 0);
        assert_eq!(project.agent(id).unwrap().resume.paused_until, HELD);

        // A turn that goes well starts the count again.
        let agent = project.agent_mut(id).unwrap();
        user_wrote(agent);
        agent.resume.tries = 3;
        succeeded(&mut project, id);
        assert_eq!(project.agent(id).unwrap().resume.tries, 0);
    }

    #[test]
    fn the_lead_hears_of_the_pause_and_the_resume_once() {
        let (mut project, id, _) = working();
        let lead = project.parent_of(id).unwrap();
        project.agent_mut(lead).unwrap().inbox.clear();

        // Limited twice in a row: one message.
        pause(&mut project, id, "rate limit", NOW, 0);
        pause(&mut project, id, "rate limit", NOW, 0);
        succeeded(&mut project, id);
        succeeded(&mut project, id);

        let worker = project.agent(id).unwrap().name.clone();
        let mail = &project.agent(lead).unwrap().inbox;
        assert_eq!(
            *mail,
            [
                format!("[from system] {worker} is paused by a usage limit"),
                format!("[from system] {worker} resumed after a usage limit"),
            ]
        );
    }

    #[test]
    fn a_new_turn_after_a_failed_one_no_longer_needs_the_user() {
        let (mut project, id, card) = working();
        assert!(!pause(&mut project, id, "it broke", NOW, 0));
        // What the app does for an ordinary error.
        project.agent_mut(id).unwrap().needs_user = true;
        project
            .cards
            .iter_mut()
            .find(|c| c.id == card)
            .unwrap()
            .needs_user = true;
        started(&mut project, id, &[], &[]);
        assert_eq!(needs_user(&project, id, card), (false, false));

        // A question to the user is not a failure and stays.
        project.agent_mut(id).unwrap().needs_user = true;
        started(&mut project, id, &[], &[]);
        assert!(project.agent(id).unwrap().needs_user);
    }

    /// An app whose only project has a worker paused by a limit.
    fn paused_app() -> (crate::App, AgentId, u64) {
        // Not in demo mode, which ignores Stop and Cancel. `test_app` saves
        // to a folder of its own.
        let mut app = crate::tests::test_app();
        let (mut project, id, card) = working();
        assert!(pause(&mut project, id, "usage limit reached", NOW, 0));
        // Still waiting by the real clock.
        project.agent_mut(id).unwrap().resume.paused_until = crate::model::now() + 3600;
        app.state.projects = vec![project];
        app.state.current = Some(0);
        (app, id, card)
    }

    /// Neither the retry nor the watchdog starts it, long after the pause.
    fn stays_stopped(app: &mut crate::App, id: AgentId) {
        let later = crate::model::now() + 86_400;
        let project = &mut app.state.projects[0];
        tick(project, later, 0);
        tick(project, later + 2 * IDLE_LIMIT, 0);
        let _ = app.after_change(0);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.stopped_by_user && !agent.busy);
        assert!(!app.turns.contains_key(&(0, id)));
        assert_eq!(agent.resume.paused_until, 0);
        assert_eq!(agent.resume.nudges, 0);
    }

    #[test]
    fn a_stop_during_a_limit_pause_wins() {
        let (mut app, id, _) = paused_app();
        let _ = app.update(crate::Message::Stop(id));
        stays_stopped(&mut app, id);
    }

    #[test]
    fn the_watchdog_leaves_a_stopped_worker_alone() {
        let (mut app, id, _) = paused_app();
        // Stopped with no mail and an unfinished card.
        let agent = app.state.projects[0].agent_mut(id).unwrap();
        agent.inbox.clear();
        agent.resume = Resume::default();
        let _ = app.update(crate::Message::Stop(id));

        let project = &mut app.state.projects[0];
        tick(project, NOW, 0);
        tick(project, NOW + 2 * IDLE_LIMIT, 0);
        let agent = project.agent(id).unwrap();
        assert!(agent.inbox.is_empty());
        assert_eq!(agent.resume.nudges, 0);
    }

    #[test]
    fn mail_from_another_agent_waits_for_a_stopped_worker() {
        let (mut app, id, card) = paused_app();
        let _ = app.update(crate::Message::Stop(id));
        app.state.projects[0].deliver(id, "lead:web", "carry on");

        stays_stopped(&mut app, id);
        let project = &app.state.projects[0];
        assert_eq!(
            project.agent(id).unwrap().inbox,
            ["[from lead] task", "[from lead:web] carry on"]
        );
        // Its card does not claim that it is working.
        let card = project.cards.iter().find(|c| c.id == card).unwrap();
        assert_ne!(card.kind, crate::model::Kind::Working);
    }

    #[test]
    fn a_stop_is_remembered_after_a_restart() {
        let (mut app, id, _) = paused_app();
        let _ = app.update(crate::Message::Stop(id));
        let saved = serde_json::to_string(&app.state.projects[0]).unwrap();
        let loaded: Project = serde_json::from_str(&saved).unwrap();
        assert!(!may_start(loaded.agent(id).unwrap()));
    }

    #[test]
    fn a_cancelled_worker_never_starts_again() {
        let (mut app, id, card) = paused_app();
        // The first click asks, the second one does it.
        let _ = app.update(crate::Message::CancelCard(card));
        let _ = app.update(crate::Message::CancelCard(card));
        app.state.projects[0].deliver(id, "lead:web", "carry on");
        let later = crate::model::now() + 86_400;
        tick(&mut app.state.projects[0], later, 0);
        let _ = app.after_change(0);

        assert!(app.state.projects[0].agent(id).is_none());
        assert!(!app.turns.contains_key(&(0, id)));
    }

    #[test]
    fn a_user_message_lifts_the_stop_and_delivers_the_waiting_mail() {
        let (mut app, id, _) = paused_app();
        let _ = app.update(crate::Message::Stop(id));
        app.state.projects[0].deliver(id, "lead:web", "later");
        // Not even a turn that starts lifts it.
        started(&mut app.state.projects[0], id, &[], &[]);
        assert!(app.state.projects[0].agent(id).unwrap().stopped_by_user);

        let _ = app.answer(id, "carry on");
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(!agent.stopped_by_user && agent.busy);
        let (_, mail) = app.state.projects[0]
            .agent(id)
            .unwrap()
            .unsent
            .clone()
            .unwrap();
        assert_eq!(
            mail,
            [
                "[from lead] task",
                "[from lead:web] later",
                "[from user] carry on"
            ]
        );
    }

    /// An app with a queued worker in the middle of a turn.
    fn cut_app() -> (crate::App, AgentId, u64) {
        let mut app = crate::tests::test_app();
        let (mut project, id, card) = working();
        for agent in &mut project.agents {
            agent.busy = false;
            agent.inbox.clear();
            agent.cwd = Default::default();
        }
        project.queue = vec![queue::Item {
            issue: 7,
            task: "t".to_owned(),
            card: Some(card),
            ..Default::default()
        }];
        let card_of = project.cards.iter_mut().find(|c| c.id == card).unwrap();
        card_of.done = false;
        card_of.finished = None;
        app.state.projects = vec![project];
        app.state.current = Some(0);
        app.state.projects[0].deliver(id, "lead:web", "go");
        let _ = app.after_change(0);
        // The tool has the prompt.
        let number = app.turns[&(0, id)].number;
        let session = crate::runner::RunEvent::Session("s".to_owned());
        let _ = app.update(crate::Message::Run(0, id, number, session));
        (app, id, card)
    }

    /// Closes the app and starts it again from what it would have saved.
    fn restart(app: &crate::App) -> crate::App {
        let saved = serde_json::to_string(&app.state).unwrap();
        let mut app = crate::tests::test_app();
        app.state = serde_json::from_str(&saved).unwrap();
        let _ = app.restart_cut_turns();
        app
    }

    fn finish(app: &mut crate::App, id: AgentId) {
        let number = app.turns[&(0, id)].number;
        let end = crate::runner::RunEvent::Finished { error: None };
        let _ = app.update(crate::Message::Run(0, id, number, end));
    }

    fn agent_of(app: &crate::App, id: AgentId) -> &Agent {
        app.state.projects[0].agent(id).unwrap()
    }

    fn notes_of_cuts(app: &crate::App, id: AgentId) -> usize {
        let entries = &agent_of(app, id).transcript;
        entries.iter().filter(|e| e.text == CUT).count()
    }

    /// How often "continue" is in the running turn or waits for the next.
    fn continues(app: &crate::App, id: AgentId) -> usize {
        let agent = agent_of(app, id);
        let sent = agent.unsent.iter().flat_map(|(_, mail)| mail);
        agent
            .inbox
            .iter()
            .chain(sent)
            .filter(|m| *m == CONTINUE)
            .count()
    }

    #[test]
    fn a_cut_turn_is_noted_and_continued_once() {
        let (app, id, _) = cut_app();
        let mut app = restart(&app);
        assert_eq!((notes_of_cuts(&app, id), continues(&app, id)), (1, 1));
        assert!(app.turns.contains_key(&(0, id)));
        assert_eq!(agent_of(&app, id).session.as_deref(), Some("s"));
        assert_eq!(app.state.projects[0].queue[0].failed, 1);

        // Closed again before the tool answered: still one "continue".
        let again = restart(&app);
        assert_eq!(continues(&again, id), 1);

        // After a turn that ended, a second start continues nothing.
        finish(&mut app, id);
        let app = restart(&app);
        assert_eq!(notes_of_cuts(&app, id), 1);
        assert!(!app.turns.contains_key(&(0, id)));
    }

    #[test]
    fn a_stop_or_a_rest_means_no_restart() {
        type Change = fn(&mut Project, AgentId, u64);
        let cases: [Change; 4] = [
            |p, id, _| user_stopped(p.agent_mut(id).unwrap()),
            |p, _, card| p.cards.iter_mut().find(|c| c.id == card).unwrap().done = true,
            |p, _, card| p.cards.iter_mut().find(|c| c.id == card).unwrap().closed = true,
            |p, _, _| p.queue[0].failed = queue::MAX_FAILURES,
        ];
        for (case, change) in cases.into_iter().enumerate() {
            let (mut app, id, card) = cut_app();
            change(&mut app.state.projects[0], id, card);
            let app = restart(&app);
            assert_eq!(notes_of_cuts(&app, id), 1);
            assert_eq!(continues(&app, id), 0);
            assert!(!app.turns.contains_key(&(0, id)), "{case}");
        }
    }

    #[test]
    fn a_stop_in_the_app_leaves_no_cut_turn() {
        let (mut app, id, _) = cut_app();
        // Not demo mode, so Stop works.
        let _ = app.update(crate::Message::Stop(id));
        assert!(!agent_of(&app, id).in_flight);
        assert_eq!(notes_of_cuts(&restart(&app), id), 0);
    }

    #[test]
    fn a_turn_that_keeps_taking_the_app_down_is_given_up() {
        let (app, id, _) = cut_app();
        let app = restart(&restart(&app));
        assert!(app.turns.contains_key(&(0, id)));
        let app = restart(&app);
        assert!(!app.turns.contains_key(&(0, id)));
        assert_eq!(app.state.projects[0].queue[0].failed, 3);
        assert!(!agent_of(&app, id).error.is_empty());
        assert!(!restart(&app).turns.contains_key(&(0, id)));

        // An agent with no queued task has its own count.
        let (mut app, id, _) = cut_app();
        app.state.projects[0].queue.clear();
        let app = restart(&restart(&restart(&app)));
        assert!(!app.turns.contains_key(&(0, id)));
    }

    #[test]
    fn a_restart_after_two_other_failures_shows_the_last_reason() {
        let (mut app, id, _) = cut_app();
        app.state.projects[0].queue[0].failed = 2;
        let app = restart(&restart(&app));
        let item = &app.state.projects[0].queue[0];
        assert_eq!(item.last_failure, queue::RESTART);
        assert!(
            agent_of(&app, id)
                .error
                .contains("failed 3 times. Last reason: its turn was cut when the app closed.")
        );
    }

    #[test]
    fn a_pause_does_not_replace_a_queued_tasks_last_failure() {
        for why in [crate::session::NOT_STARTED, "usage limit reached"] {
            let (mut app, id, _) = cut_app();
            let item = &mut app.state.projects[0].queue[0];
            item.failed = 2;
            item.last_failure = "earlier".to_owned();
            let number = app.turns[&(0, id)].number;
            let event = crate::runner::RunEvent::Finished {
                error: Some(why.to_owned()),
            };
            let _ = app.update(crate::Message::Run(0, id, number, event));
            let item = &app.state.projects[0].queue[0];
            assert_eq!((item.failed, item.last_failure.as_str()), (2, "earlier"));
        }
    }

    #[test]
    fn cut_turns_wait_for_a_free_slot() {
        let (mut app, id, _) = cut_app();
        let project = &mut app.state.projects[0];
        project.queue.clear();
        project.max_running = 2;
        project.repos[0].max_workers = 0;
        let mut worker = project.agent(id).unwrap().clone();
        project
            .agents
            .retain(|a| !matches!(a.role, Role::Worker { .. }));
        for n in 0..8 {
            worker.id = 900 + n;
            worker.name = format!("worker:{}", worker.id);
            project.agents.push(worker.clone());
        }
        let app = restart(&app);
        assert_eq!(app.turns.len(), 2);
        // The others keep their "continue" for later.
        assert!((900..908).all(|id| continues(&app, id) == 1));
    }

    #[test]
    fn data_saved_before_the_marker_has_no_cut_turn() {
        let old = include_str!("testdata/state-0.10.13.json");
        let mut state: crate::model::State = serde_json::from_str(old).expect("old data loads");
        assert!(!cut_turns(&mut state.projects[0]));
    }

    #[test]
    fn writing_to_a_busy_agent_is_not_a_stop() {
        let (mut app, id, _) = paused_app();
        let _ = app.answer(id, "go");
        let _ = app.answer(id, "and this");
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(!agent.stopped_by_user && agent.busy);
    }

    #[test]
    fn a_quiet_worker_is_reminded_a_few_times() {
        let (mut project, id, _) = working();
        let mut now = NOW;
        tick(&mut project, now, 0);
        for round in 1..=MAX_NUDGES + 2 {
            now += IDLE_LIMIT;
            tick(&mut project, now, 0);
            let agent = project.agent_mut(id).unwrap();
            assert_eq!(agent.resume.nudges, round.min(MAX_NUDGES));
            assert_eq!(agent.inbox.len(), usize::from(round <= MAX_NUDGES));
            agent.inbox.clear();
            tick(&mut project, now, 0);
        }
    }

    /// Runs the watchdog until it has nothing more to do; the inbox is
    /// emptied after each round, as a started turn would.
    fn quiet_rounds(project: &mut Project, id: AgentId, rounds: u32) -> u64 {
        let mut now = NOW;
        tick(project, now, 0);
        for _ in 0..rounds {
            now += IDLE_LIMIT;
            tick(project, now, 0);
            project.agent_mut(id).unwrap().inbox.clear();
            tick(project, now, 0);
        }
        now
    }

    fn lead_mail(project: &Project, id: AgentId) -> usize {
        let lead = project.parent_of(id).unwrap();
        project
            .agent(lead)
            .unwrap()
            .inbox
            .iter()
            .filter(|m| m.contains("marked lost"))
            .count()
    }

    #[test]
    fn three_nudges_then_lost_and_the_lead_hears_once() {
        let (mut project, id, _) = working();
        project.agent_mut(id).unwrap().ready = true;
        let lead = project.parent_of(id).unwrap();
        project.agent_mut(lead).unwrap().inbox.clear();
        quiet_rounds(&mut project, id, MAX_NUDGES);
        let agent = project.agent(id).unwrap();
        assert_eq!(agent.resume.nudges, MAX_NUDGES);
        assert!(!agent.resume.lost, "the last reminder gets its quiet spell");
        let now = quiet_rounds(&mut project, id, MAX_NUDGES + 1);
        let agent = project.agent(id).unwrap();
        assert!(agent.resume.lost);
        assert_eq!(agent.resume.nudges, MAX_NUDGES);
        assert!(agent.inbox.is_empty(), "no further nudge");
        assert_eq!(lead_mail(&project, id), 1);
        // Much later, still the same: no new nudge, no second message.
        tick(&mut project, now + 10 * IDLE_LIMIT, 0);
        tick(&mut project, now + 20 * IDLE_LIMIT, 0);
        assert!(project.agent(id).unwrap().inbox.is_empty());
        assert_eq!(lead_mail(&project, id), 1);
    }

    #[test]
    fn a_stopped_worker_is_never_nudged_or_lost() {
        let (mut project, id, _) = working();
        project.agent_mut(id).unwrap().ready = true;
        user_stopped(project.agent_mut(id).unwrap());
        let lead = project.parent_of(id).unwrap();
        project.agent_mut(lead).unwrap().inbox.clear();
        quiet_rounds(&mut project, id, MAX_NUDGES + 3);
        let agent = project.agent(id).unwrap();
        assert!(agent.stopped_by_user && !agent.resume.lost);
        assert_eq!(agent.resume.nudges, 0);
        assert!(agent.inbox.is_empty());
        assert_eq!(lead_mail(&project, id), 0);
    }

    #[test]
    fn lost_ends_when_a_turn_starts_or_the_user_writes() {
        let (mut project, id, _) = working();
        project.agent_mut(id).unwrap().resume.lost = true;
        started(&mut project, id, &[], &[]);
        assert!(!project.agent(id).unwrap().resume.lost);
        let agent = project.agent_mut(id).unwrap();
        agent.resume.lost = true;
        user_wrote(agent);
        assert!(!agent.resume.lost);
    }

    /// A worker whose reminders are used up, ready to be lost.
    fn spent_worker() -> (Project, AgentId, u64) {
        let (mut project, id, card) = working();
        project.agent_mut(id).unwrap().ready = true;
        let lead = project.parent_of(id).unwrap();
        project.agent_mut(lead).unwrap().inbox.clear();
        quiet_rounds(&mut project, id, MAX_NUDGES);
        (project, id, card)
    }

    #[test]
    fn lost_then_a_turn_then_quiet_again_tells_the_lead_no_second_time() {
        let (mut project, id, _) = spent_worker();
        quiet_rounds(&mut project, id, MAX_NUDGES + 1);
        assert!(project.agent(id).unwrap().resume.lost);
        // Somebody else wakes it; it runs, then goes quiet again.
        started(&mut project, id, &[], &["[from lead] hi".to_owned()]);
        assert!(!project.agent(id).unwrap().resume.lost);
        quiet_rounds(&mut project, id, MAX_NUDGES + 3);
        let agent = project.agent(id).unwrap();
        assert!(!agent.resume.lost, "not marked again");
        assert!(agent.inbox.is_empty());
        assert_eq!(lead_mail(&project, id), 1);
        // The user writing starts a new episode.
        user_wrote(project.agent_mut(id).unwrap());
        quiet_rounds(&mut project, id, 2 * MAX_NUDGES + 2);
        assert!(project.agent(id).unwrap().resume.lost);
        assert_eq!(lead_mail(&project, id), 2);
    }

    #[test]
    fn lost_and_told_are_saved() {
        let (mut project, id, _) = spent_worker();
        quiet_rounds(&mut project, id, MAX_NUDGES + 1);
        let json = serde_json::to_string(&project.agent(id).unwrap().resume).unwrap();
        let back: Resume = serde_json::from_str(&json).unwrap();
        assert!(back.lost && back.told && back.nudges == MAX_NUDGES);
    }

    #[test]
    fn cards_waiting_on_the_user_or_merged_are_never_lost() {
        for merged in [false, true] {
            let (mut project, id, card) = spent_worker();
            let item = project.cards.iter_mut().find(|c| c.id == card).unwrap();
            if merged {
                item.merged = true;
            } else {
                item.needs_user = true;
            }
            quiet_rounds(&mut project, id, MAX_NUDGES + 3);
            let agent = project.agent(id).unwrap();
            assert!(!agent.resume.lost && !agent.resume.told);
            assert_eq!(lead_mail(&project, id), 0);
        }
    }

    #[test]
    fn a_worker_with_no_lead_is_lost_and_nobody_is_told() {
        let (mut project, id, _) = spent_worker();
        let lead = project.parent_of(id).unwrap();
        project.agents.retain(|a| a.id != lead);
        assert!(project.parent_of(id).is_none());
        quiet_rounds(&mut project, id, MAX_NUDGES + 1);
        assert!(project.agent(id).unwrap().resume.lost);
    }

    #[test]
    fn a_retry_after_giving_up_gets_its_reminders_again() {
        let (mut project, id, _) = working();
        project.agent_mut(id).unwrap().ready = true;
        give_up(&mut project, id);
        quiet_rounds(&mut project, id, 3);
        assert!(!project.agent(id).unwrap().resume.lost);
        // Retry is a message from the user.
        user_wrote(project.agent_mut(id).unwrap());
        project.agent_mut(id).unwrap().error.clear();
        quiet_rounds(&mut project, id, 1);
        assert_eq!(project.agent(id).unwrap().resume.nudges, 1);
    }

    fn chief_mail(project: &Project) -> usize {
        let chief = project.chief().unwrap();
        chief
            .inbox
            .iter()
            .filter(|m| m.contains("its team lead did not act"))
            .count()
    }

    fn user_lines(project: &Project) -> usize {
        let chief = project.chief().unwrap();
        chief
            .transcript
            .iter()
            .filter(|e| e.text.contains("nobody has acted"))
            .count()
    }

    /// A worker that was just marked lost, with the time that happened.
    fn just_lost() -> (Project, AgentId, u64) {
        let (mut project, id, _) = spent_worker();
        let now = quiet_rounds(&mut project, id, MAX_NUDGES + 1);
        assert!(project.agent(id).unwrap().resume.lost);
        let chief = project.chief().unwrap().id;
        project.agent_mut(chief).unwrap().inbox.clear();
        (project, id, now)
    }

    #[test]
    fn each_level_hears_once_per_episode() {
        let (mut project, id, now) = just_lost();
        // Less than one quiet spell later: nobody new is told.
        tick(&mut project, now + IDLE_LIMIT - 1, 0);
        assert_eq!(chief_mail(&project), 0);
        // One spell later the orchestrator hears, once.
        tick(&mut project, now + IDLE_LIMIT, 0);
        tick(&mut project, now + IDLE_LIMIT + 1, 0);
        assert_eq!(chief_mail(&project), 1);
        assert_eq!(user_lines(&project), 0);
        assert_eq!(project.agent(id).unwrap().resume.escalated, 1);
        // Another spell later the user is shown, once.
        tick(&mut project, now + 2 * IDLE_LIMIT, 0);
        assert_eq!(user_lines(&project), 1);
        assert_eq!(project.agent(id).unwrap().resume.escalated, 2);
        // Then never again, however long it lasts.
        for n in 3..30 {
            tick(&mut project, now + n * IDLE_LIMIT, 0);
        }
        assert_eq!((lead_mail(&project, id), chief_mail(&project)), (1, 1));
        assert_eq!(user_lines(&project), 1);
        // Nothing was started or sent to the worker.
        let agent = project.agent(id).unwrap();
        assert!(agent.inbox.is_empty() && agent.resume.lost);
        // The card says who acts next.
        let text = crate::status::of_agent(&project, project.agent(id).unwrap()).text(0);
        assert!(text.contains("You act next"), "{text}");
    }

    #[test]
    fn no_message_repeats_after_a_restart() {
        let (mut project, id, now) = just_lost();
        tick(&mut project, now + IDLE_LIMIT, 0);
        assert_eq!(chief_mail(&project), 1);
        let json = serde_json::to_string(&project.agent(id).unwrap().resume).unwrap();
        project.agent_mut(id).unwrap().resume = serde_json::from_str(&json).unwrap();
        let chief = project.chief().unwrap().id;
        project.agent_mut(chief).unwrap().inbox.clear();
        // Restart, much later: only the next level is said, nothing twice.
        tick(&mut project, now + 2 * IDLE_LIMIT, 0);
        tick(&mut project, now + 10 * IDLE_LIMIT, 0);
        assert_eq!(chief_mail(&project), 0);
        assert_eq!(user_lines(&project), 1);
        assert_eq!(lead_mail(&project, id), 1);
    }

    #[test]
    fn a_user_stop_ends_the_climb_and_starts_nothing() {
        let (mut project, id, now) = just_lost();
        user_stopped(project.agent_mut(id).unwrap());
        for n in 1..10 {
            tick(&mut project, now + n * IDLE_LIMIT, 0);
        }
        assert_eq!((chief_mail(&project), user_lines(&project)), (0, 0));
        assert!(project.agent(id).unwrap().inbox.is_empty());
        // Stopped between the levels: the user level is not reached either.
        let (mut project, id, now) = just_lost();
        tick(&mut project, now + IDLE_LIMIT, 0);
        user_stopped(project.agent_mut(id).unwrap());
        for n in 2..10 {
            tick(&mut project, now + n * IDLE_LIMIT, 0);
        }
        assert_eq!((chief_mail(&project), user_lines(&project)), (1, 0));
    }

    #[test]
    fn the_user_writing_or_a_turn_starting_ends_the_episode() {
        let (mut project, id, now) = just_lost();
        tick(&mut project, now + IDLE_LIMIT, 0);
        user_wrote(project.agent_mut(id).unwrap());
        let agent = project.agent(id).unwrap();
        assert_eq!((agent.resume.escalated, agent.resume.told_at), (0, 0));
        assert!(!agent.resume.lost && !agent.resume.told);
    }

    #[test]
    fn the_quiet_minutes_setting_sets_every_spell() {
        let (mut project, id, _) = working();
        project.quiet_minutes = 2;
        project.agent_mut(id).unwrap().ready = true;
        let mut now = NOW;
        tick(&mut project, now, 0);
        now += 119;
        tick(&mut project, now, 0);
        assert_eq!(project.agent(id).unwrap().resume.nudges, 0);
        now += 1;
        tick(&mut project, now, 0);
        assert_eq!(project.agent(id).unwrap().resume.nudges, 1);
        // Out of range values are held to the limits.
        project.quiet_minutes = 0;
        project.agent_mut(id).unwrap().inbox.clear();
        tick(&mut project, now, 0);
        tick(&mut project, now + 59, 0);
        assert_eq!(project.agent(id).unwrap().resume.nudges, 1);
        tick(&mut project, now + 60, 0);
        assert_eq!(project.agent(id).unwrap().resume.nudges, 2);
        assert_eq!(default_quiet_minutes() * 60, IDLE_LIMIT as u32);
    }

    #[test]
    fn a_lead_that_acted_gets_no_message_to_the_orchestrator() {
        let (mut project, id, now) = just_lost();
        // The lead moves the card during the spell.
        let card = project.cards.iter_mut().find(|c| c.worker == id).unwrap();
        crate::card_tools::record(card, "moved to Done by lead".to_owned());
        card.marks.history.last_mut().unwrap().at = now + 5;
        tick(&mut project, now + IDLE_LIMIT, 0);
        assert_eq!(chief_mail(&project), 0);
        assert_eq!(project.agent(id).unwrap().resume.escalated, 0);
        // Silence after that spell is passed up, once.
        tick(&mut project, now + 2 * IDLE_LIMIT, 0);
        assert_eq!(chief_mail(&project), 1);
        // The orchestrator then writes to the worker: the user is not shown.
        let agent = project.agent_mut(id).unwrap();
        agent.push(Who::From("chief".to_owned()), "hi");
        agent.transcript.last_mut().unwrap().at = now + 2 * IDLE_LIMIT + 5;
        tick(&mut project, now + 3 * IDLE_LIMIT, 0);
        assert_eq!(user_lines(&project), 0);
    }

    #[test]
    fn lost_woken_then_quiet_again_does_not_repeat() {
        let (mut project, id, now) = just_lost();
        tick(&mut project, now + IDLE_LIMIT, 0);
        assert_eq!(chief_mail(&project), 1);
        // Woken by a turn, then quiet again with reminders spent.
        started(&mut project, id, &[], &["[from lead] hi".to_owned()]);
        quiet_rounds(&mut project, id, 2 * MAX_NUDGES + 4);
        assert_eq!((lead_mail(&project, id), chief_mail(&project)), (1, 1));
        assert_eq!(user_lines(&project), 0);
    }

    #[test]
    fn an_old_save_with_no_time_starts_its_spell_on_load() {
        let (mut project, id, now) = just_lost();
        project.agent_mut(id).unwrap().resume.told_at = 0;
        tick(&mut project, now + 50 * IDLE_LIMIT, 0);
        assert_eq!(chief_mail(&project), 0);
        tick(&mut project, now + 51 * IDLE_LIMIT, 0);
        assert_eq!(chief_mail(&project), 1);
    }

    #[test]
    fn lost_to_the_user_needs_you_until_the_user_writes_or_the_card_moves() {
        let (mut project, id, now) = just_lost();
        let before = crate::status::needs_you_count(&project, None);
        tick(&mut project, now + IDLE_LIMIT, 0);
        tick(&mut project, now + 2 * IDLE_LIMIT, 0);
        assert_eq!(crate::status::needs_you_count(&project, None), before + 1);
        let card = project.cards.iter().find(|c| c.worker == id).unwrap();
        let state = crate::status::of_card(&project, card);
        assert_eq!(state.kind(), crate::model::Kind::NeedsYou);
        // Merged: never shown.
        project
            .cards
            .iter_mut()
            .find(|c| c.worker == id)
            .unwrap()
            .merged = true;
        assert_eq!(crate::status::needs_you_count(&project, None), before);
        project
            .cards
            .iter_mut()
            .find(|c| c.worker == id)
            .unwrap()
            .merged = false;
        user_wrote(project.agent_mut(id).unwrap());
        assert_eq!(crate::status::needs_you_count(&project, None), before);
    }

    #[test]
    fn the_app_refreshing_a_card_is_not_the_lead_acting() {
        let (mut project, id, now) = just_lost();
        let card = project.cards.iter_mut().find(|c| c.worker == id).unwrap();
        card.updated = now + 5;
        tick(&mut project, now + IDLE_LIMIT, 0);
        assert_eq!(chief_mail(&project), 1);
    }

    #[test]
    fn the_setting_also_sets_when_queued_mail_starts_a_turn() {
        let (mut project, id, _) = working();
        project.quiet_minutes = MIN_QUIET;
        // Only this worker may start something.
        for other in project.agents.iter_mut().filter(|a| a.id != id) {
            other.ready = false;
        }
        let agent = project.agent_mut(id).unwrap();
        agent.ready = true;
        agent.inbox.push_back("[from lead] hi".to_owned());
        assert!(!tick(&mut project, NOW, 0));
        assert!(!tick(&mut project, NOW + 59, 0));
        assert!(tick(&mut project, NOW + 60, 0));
    }

    #[test]
    fn a_lost_worker_with_queued_mail_that_never_starts_still_escalates() {
        let (mut project, id, now) = just_lost();
        // Mail waits but no turn starts (for example, no free slot).
        project
            .agent_mut(id)
            .unwrap()
            .inbox
            .push_back("[from lead] hi".to_owned());
        project.agent_mut(id).unwrap().ready = false;
        tick(&mut project, now + IDLE_LIMIT, 0);
        assert_eq!(chief_mail(&project), 1);
        tick(&mut project, now + 2 * IDLE_LIMIT, 0);
        assert_eq!(user_lines(&project), 1);
        assert_eq!(project.agent(id).unwrap().resume.escalated, 2);
    }
}
