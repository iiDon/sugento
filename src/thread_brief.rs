//! What a card thread's own orchestrator chat is told instead of the whole
//! General history: one card's brief and a small brief of the project.
//! Also the decisions list the threads share.
//!
//! A new chat gets the whole brief. After that a chat is told only what
//! changed since its last turn, so a report or a moved card does not send
//! the whole brief again.

use serde::{Deserialize, Serialize};

use crate::model::{Agent, Project, Role, Thread, Who};

/// Decisions kept, newest last. Older ones fall off.
const KEEP_DECISIONS: usize = 12;
/// Longest decision line, in characters.
const DECISION_CHARS: usize = 160;
/// Most steps named in a brief.
const MAX_STEPS: usize = 8;
/// Longest last report in a brief, in characters.
const REPORT_CHARS: usize = 300;

/// What a card thread's chat has been told, so its next turn is told only
/// what changed.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Told {
    /// The card: title, state, lead, pull request, steps.
    #[serde(default)]
    pub card: String,
    /// The open cards by column.
    #[serde(default)]
    pub board: String,
    /// `Project::decided` when it was told: later decisions are new to it.
    #[serde(default)]
    pub decided: u64,
}

/// Writes one decision line for the other threads to know. The same line is
/// not written twice in a row.
pub fn decide(project: &mut Project, card: u64, what: &str) {
    let Some(title) = project
        .cards
        .iter()
        .find(|c| c.id == card)
        .map(|c| &c.title)
    else {
        return;
    };
    let title = crate::card_design::clean(title);
    let what = crate::card_design::clean(what);
    if what.is_empty() {
        return;
    }
    let line: String = format!("{title}: {what}")
        .chars()
        .take(DECISION_CHARS)
        .collect();
    if project.decisions.last() == Some(&line) {
        return;
    }
    project.decisions.push(line);
    project.decided += 1;
    let extra = project.decisions.len().saturating_sub(KEEP_DECISIONS);
    let first = project.decided - project.decisions.len() as u64 + 1;
    let dropped = project.decisions.drain(..extra);
    if let Some(chief) = project.agents.iter_mut().find(|a| a.role == Role::Chief) {
        for (number, line) in (first..).zip(dropped) {
            // The running General turn can still be rejected after Session.
            if number > chief.decided || (chief.in_flight && chief.cut_thread == Thread::General) {
                chief.pending_decisions.push((number, line));
            }
        }
    }
}

/// The decisions written after a chat saw `seen` of them (a count of
/// `Project::decided`), newest last.
fn decided_since(project: &Project, seen: u64) -> &[String] {
    let new = project.decided.saturating_sub(seen);
    let all = project.decisions.len();
    let new = usize::try_from(new).unwrap_or(usize::MAX).min(all);
    &project.decisions[all - new..]
}

/// The decision lines under a heading, or nothing when there are none.
fn listed<'a>(head: &str, lines: impl IntoIterator<Item = &'a String>) -> String {
    let mut text = String::new();
    for line in lines {
        if text.is_empty() {
            text.push_str(&format!("\n{head}"));
        }
        text.push_str(&format!("\n- {line}"));
    }
    text
}

/// The open cards by column, in one line.
fn board(project: &Project) -> String {
    let mut text = "Open cards by column:".to_owned();
    let mut any = false;
    for column in project.columns.iter().filter(|c| c.shown) {
        let count = project
            .cards
            .iter()
            .filter(|c| !c.is_over() && c.kind == column.kind)
            .count();
        if count > 0 {
            text.push_str(&format!(" {} {count};", column.name));
            any = true;
        }
    }
    if !any {
        text.push_str(" none.");
    }
    text
}

/// The small brief every card thread shares: the project, columns with
/// counts, and the decisions so far.
pub fn project_brief(project: &Project) -> String {
    format!(
        "Project {}. {}{}",
        crate::quoted(&project.name),
        board(project),
        listed("Decisions so far:", &project.decisions)
    )
}

/// One open card in one line: "(title: ...). State: ... Lead: ...", with its
/// pull request and steps. None when the card is gone or over.
fn card_line(project: &Project, card: u64) -> Option<String> {
    let found = project
        .cards
        .iter()
        .find(|c| c.id == card && !c.is_over())?;
    let lead = project
        .lead_of(found.repo)
        .map_or("none", |a| a.name.as_str());
    let state = project
        .column_of(found.kind)
        .map_or(found.kind.title(), |c| c.name.as_str());
    let mut text = format!(
        "(title: {}). State: {}. Lead: `{lead}`. Worker: `worker:{}`.",
        crate::quoted(&found.title),
        crate::card_design::clean(state),
        found.worker,
    );
    if let Some(pr) = &found.pr {
        let (_, label, _) = pr.placement();
        text.push_str(&format!(
            " Pull request #{} ({}): {}.",
            pr.number,
            crate::card_design::clean(&pr.state),
            crate::card_design::clean(&label)
        ));
    }
    if !found.design.steps.is_empty() {
        let steps: Vec<String> = found
            .design
            .steps
            .iter()
            .take(MAX_STEPS)
            .map(|s| {
                let title: String = crate::card_design::clean(&s.title)
                    .chars()
                    .take(40)
                    .collect();
                format!("{title} ({:?})", s.state)
            })
            .collect();
        text.push_str(&format!(" Steps: {}.", steps.join(", ")));
    }
    Some(text)
}

/// The newest report a lead or worker made in the card's thread, short.
fn last_report(project: &Project, card: u64) -> String {
    project
        .agents
        .iter()
        .find(|a| a.role == crate::model::Role::Chief)
        .and_then(|chief| {
            chief
                .transcript
                .iter()
                .rev()
                .find(|e| e.thread == Thread::Card(card) && matches!(e.who, Who::From(_)))
        })
        .map(|e| crate::card_design::clean(&e.text))
        .map(|t| t.chars().take(REPORT_CHARS).collect::<String>())
        .unwrap_or_default()
}

/// The whole brief of one open card thread: the card, then the project. None
/// when the card is gone or over.
pub fn brief(project: &Project, card: u64) -> Option<String> {
    let mut text = format!(
        "[from system] This chat is only about card #{card} {}",
        card_line(project, card)?
    );
    let last = last_report(project, card);
    if !last.is_empty() {
        text.push_str(&format!(" Last report: {}", crate::quoted(&last)));
    }
    text.push('\n');
    text.push_str(&project_brief(project));
    text.push_str(
        "\nYou do not have the General chat. Talk about other cards or new work belongs in General.",
    );
    Some(text)
}

/// What a card thread's chat is told as its turn starts, and what it knows
/// after. A new chat (`told` is None) gets the whole brief. A chat that has
/// one gets only what changed: the card, the column counts, new decisions.
/// It is not told the last report again: that came to it as mail. Nothing is
/// said when nothing changed. None when the card is gone or over.
pub fn tell(project: &Project, card: u64, told: Option<&Told>) -> Option<(Option<String>, Told)> {
    let now = Told {
        card: card_line(project, card)?,
        board: board(project),
        decided: project.decided,
    };
    // An older save (or an interrupted turn) can have a session id but
    // no trustworthy baseline for this chat.
    let Some(told) = told.filter(|t| !t.card.is_empty()) else {
        return Some((brief(project, card), now));
    };
    let mut text = String::new();
    if now.card != told.card {
        text.push_str(&format!("\nCard #{card} {}", now.card));
    }
    if now.board != told.board {
        text.push_str(&format!("\n{}", now.board));
    }
    text.push_str(&listed(
        "New decisions:",
        decided_since(project, told.decided),
    ));
    let said = (!text.is_empty()).then(|| format!("[from system] Since your last message:{text}"));
    Some((said, now))
}

/// A session id acknowledges the prompt, but a later empty Claude result
/// or limit can explicitly reject it. Keep enough to undo that acknowledgement.
pub struct General {
    through: u64,
    before: u64,
}

impl General {
    pub fn new(project: &Project, agent: &Agent) -> Self {
        Self {
            through: project.decided,
            before: agent.session.as_ref().map_or(0, |_| agent.decided),
        }
    }

    pub fn received(&self, agent: &mut Agent) {
        agent.decided = self.through;
    }

    pub fn finish(&self, agent: &mut Agent, rejected: bool) {
        if rejected {
            agent.decided = self.before;
        }
        agent.pending_decisions.retain(|(n, _)| *n > agent.decided);
    }
}

/// The decisions the General chat has not been told yet: all of them for a
/// new chat (`seen` is None), else the ones written after it saw `seen`.
/// None when there is nothing new.
pub fn for_general(project: &Project, seen: Option<u64>) -> Option<String> {
    let (head, lines) = match seen {
        None => (
            "Decisions made in card threads so far:",
            &project.decisions[..],
        ),
        Some(seen) => (
            "New decisions made in card threads:",
            decided_since(project, seen),
        ),
    };
    let chief = project.chief()?;
    let older = chief
        .pending_decisions
        .iter()
        .filter(|(n, _)| *n > chief.decided)
        .map(|(_, line)| line);
    let text = listed(head, older.chain(lines));
    (!text.is_empty()).then(|| format!("[from system]{text}"))
}

/// The thread one waiting message belongs to, by what it says. Mail is filed
/// where its own chat entry was filed (a card named at the start of a report,
/// or the thread the user wrote in); the note that says the user wrote in a
/// card's thread goes with it; a "continue" goes to the thread it is for.
/// Everything else, system notes included, is General's.
pub fn thread_of(project: &Project, chief: &crate::model::Agent, text: &str) -> Thread {
    if let Some(thread) = crate::resume::continue_thread(text) {
        return project.home(thread);
    }
    const WROTE: &str = "[from system] The user wrote this in the thread of card #";
    if let Some(rest) = text.strip_prefix(WROTE) {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        return digits
            .parse()
            .map_or(Thread::General, |n| project.home(Thread::Card(n)));
    }
    let Some((from, body)) = text
        .strip_prefix("[from ")
        .and_then(|rest| rest.split_once("] "))
    else {
        return Thread::General;
    };
    let who = crate::model::sender(from);
    chief
        .transcript
        .iter()
        .rev()
        .find(|e| e.who == who && e.text == body)
        .map_or(Thread::General, |e| project.home(e.thread))
}

/// What the next turn of the agent at `index` takes from its notes and its
/// inbox. The orchestrator's turn takes only what belongs to the thread it
/// runs in; the rest waits for the turn of its own thread, so no chat is told
/// what another one handled and nothing is lost. Any other agent takes all.
/// Sets the thread the turn replies in.
pub fn take(project: &mut Project, index: usize) -> (Vec<String>, Vec<String>) {
    let agent = &mut project.agents[index];
    // Read by a turn that was stopped: said again.
    agent.notes.append(&mut agent.reading);
    if agent.role != crate::model::Role::Chief {
        let notes = std::mem::take(&mut agent.notes);
        let mail = std::mem::take(&mut agent.inbox).into();
        return (notes, mail);
    }
    let project_ref: &Project = project;
    let agent = &project_ref.agents[index];
    let of = |text: &String| thread_of(project_ref, agent, text);
    // The thread whose mail is oldest goes first, so a busy card thread cannot
    // keep General waiting (nor the other way round).
    // An automatic resend is the same turn again: the thread of the turn that
    // just ended, even when only notes are left to send.
    let target = if agent.resume.resent {
        agent.turn_thread
    } else {
        agent.inbox.front().map_or(Thread::General, of)
    };
    let (mut mine, rest): (Vec<String>, Vec<String>) =
        agent.notes.iter().cloned().partition(|n| of(n) == target);
    let (mail, rest_mail): (Vec<String>, Vec<String>) =
        agent.inbox.iter().cloned().partition(|m| of(m) == target);
    let agent = &mut project.agents[index];
    agent.notes = rest;
    agent.inbox = rest_mail.into();
    agent.reply_thread = target;
    if target == Thread::General && !mail.is_empty() && !agent.resume.resent {
        mine.extend(crate::column_time::take_note(project));
    }
    (mine, mail)
}
