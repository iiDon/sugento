//! What a card thread's own orchestrator chat is told instead of the whole
//! General history: one card's brief and a small brief of the project.
//! Also the decisions list the threads share.

use crate::model::{Project, Thread, Who};

/// Decisions kept, newest last. Older ones fall off.
const KEEP_DECISIONS: usize = 12;
/// Longest decision line, in characters.
const DECISION_CHARS: usize = 160;
/// Most steps named in a brief.
const MAX_STEPS: usize = 8;
/// Longest last report in a brief, in characters.
const REPORT_CHARS: usize = 300;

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
    let extra = project.decisions.len().saturating_sub(KEEP_DECISIONS);
    project.decisions.drain(..extra);
}

/// The small brief every card thread shares: goal, columns with counts, and
/// the decisions so far.
pub fn project_brief(project: &Project) -> String {
    let mut text = format!(
        "Project {}. Open cards by column:",
        crate::quoted(&project.name)
    );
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
    if !project.decisions.is_empty() {
        text.push_str("\nDecisions so far:");
        for line in &project.decisions {
            text.push_str(&format!("\n- {line}"));
        }
    }
    text
}

/// The brief of one open card thread: the card, then the project. None when
/// the card is gone or over.
pub fn brief(project: &Project, card: u64) -> Option<String> {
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
    let last = project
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
        .unwrap_or_default();
    let mut text = format!(
        "[from system] This chat is only about card #{card} (title: {}). State: {}. Lead: `{lead}`. Worker: `worker:{}`.",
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
