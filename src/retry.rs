//! Retry the last answer (#34): the user asks the agent to answer their last
//! message again. The message goes out again as a new turn, and the old
//! answer stays in the chat, folded as "Earlier answer", so nothing is lost.

use crate::model::{Agent, Entry, Project, Thread, Who};

/// The start of what the agent is told with the message it answers again.
const NOTE_HEAD: &str = "[from system] The user asked you to answer their next message again";
const NOTE_CARD: &str = " (in the thread of card #";
const NOTE_REST: &str = "They set your earlier answer to it aside: answer afresh, without pointing to it, and do not repeat what it already did (decisions you recorded, mail you sent).";

/// What the agent is told with the message it answers again. In a card's
/// thread it names the card, so the orchestrator's turn there takes it.
pub fn note(thread: Thread) -> String {
    match thread {
        Thread::General => format!("{NOTE_HEAD}. {NOTE_REST}"),
        Thread::Card(card) => format!("{NOTE_HEAD}{NOTE_CARD}{card}). {NOTE_REST}"),
    }
}

/// The thread a `note` is for; none for any other text.
pub fn note_thread(text: &str) -> Option<Thread> {
    let rest = text.strip_prefix(NOTE_HEAD)?;
    let Some(card) = rest.strip_prefix(NOTE_CARD) else {
        return Some(Thread::General);
    };
    let digits: String = card.chars().take_while(char::is_ascii_digit).collect();
    Some(digits.parse().map_or(Thread::General, Thread::Card))
}

/// What a retry works on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    /// The user's message, by its place in the transcript.
    pub message: usize,
    /// The answer it replaces, by its entry id.
    pub answer: u64,
}

/// An answer of the agent in words: not a question, a status card, the line
/// that says a talk moved, or an answer already set aside.
fn answer(entry: &Entry) -> bool {
    entry.who == Who::Agent
        && !entry.text.trim().is_empty()
        && entry.question.is_none()
        && entry.report.is_none()
        && entry.moved_to.is_none()
        && !entry.replaced
}

/// The agent's last answer in the chat and the user's message it answers;
/// none when the user wrote since, the agent asks something, or mail
/// started the turn. `thread` keeps the orchestrator to the thread on screen.
pub fn target(project: &Project, agent: &Agent, thread: Option<Thread>) -> Option<Target> {
    let homes = project.homes();
    let mut entries = agent
        .transcript
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, entry)| thread.is_none_or(|thread| homes.of(entry.thread) == thread));
    // Notes, steps, status cards and mail after the answer leave it the last.
    let answer = loop {
        let (_, entry) = entries.next()?;
        if answer(entry) {
            break entry.id;
        }
        if entry.who == Who::User || entry.question.is_some() {
            return None;
        }
    };
    for (at, entry) in entries {
        match entry.who {
            Who::User => {
                return Some(Target {
                    message: at,
                    answer,
                });
            }
            Who::From(_) => return None,
            _ => {}
        }
    }
    None
}

/// Whether the agent is at work, so a retry would wait or cut in: Retry is
/// off then.
pub fn busy(agent: &Agent) -> bool {
    agent.busy || agent.in_flight || !agent.inbox.is_empty()
}

/// Sets the old answer aside and gives back the message to send again, as
/// the agent got it (with its quote and images), and its thread.
pub fn take(agent: &mut Agent, target: Target) -> Option<(String, Thread)> {
    let message = agent.transcript.get(target.message)?;
    if message.who != Who::User {
        return None;
    }
    let again = (message.text.clone(), message.thread);
    let old = agent
        .transcript
        .iter_mut()
        .find(|entry| entry.id == target.answer)?;
    old.replaced = true;
    agent.notes.push(note(again.1));
    Some(again)
}

/// Whether the running turn answers a message again: the newest answer
/// before the message that started it was set aside. Such a turn may record
/// the same decision once more; it is not written twice.
pub fn retried_turn(agent: &Agent) -> bool {
    let Some(start) = agent.turn_user_entry else {
        return false;
    };
    let Some(at) = agent.transcript.iter().position(|e| e.id == start) else {
        return false;
    };
    let thread = agent.transcript[at].thread;
    agent.transcript[..at]
        .iter()
        .rev()
        .filter(|entry| entry.thread == thread)
        .find(|entry| entry.who == Who::User || (entry.who == Who::Agent && entry.replaced))
        .is_some_and(|entry| entry.replaced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ModelSpec, Role};

    fn project() -> Project {
        let mut project = crate::demo::state().projects.remove(0);
        project.agents.truncate(1);
        let chief = &mut project.agents[0];
        chief.transcript.clear();
        chief.busy = false;
        chief.in_flight = false;
        chief.inbox.clear();
        project
    }

    #[test]
    fn only_the_last_answer_to_a_user_message_is_retried() {
        let mut project = project();
        let chief = &mut project.agents[0];
        chief.push(Who::User, "Plan the page");
        chief.push(Who::Tool, "Reading a");
        chief.push(Who::Agent, "First the form.");
        chief.push(Who::Agent, "Then the tests.");
        chief.push(Who::System, "A note");
        let last = chief.transcript[3].id;
        let found = target(&project, &project.agents[0], None);
        assert_eq!(
            found,
            Some(Target {
                message: 0,
                answer: last
            })
        );
        // The user wrote since: nothing to retry.
        project.agents[0].push(Who::User, "Thanks");
        assert_eq!(target(&project, &project.agents[0], None), None);
        // A question waits for the user, not for a retry.
        let chief = &mut project.agents[0];
        chief.push(Who::Agent, "Which one?");
        chief.transcript.last_mut().unwrap().question = Some(crate::question::Question {
            id: 1,
            options: Vec::new(),
            answer: Default::default(),
        });
        assert_eq!(target(&project, &project.agents[0], None), None);
        // A turn mail started has no message of the user to send again.
        let chief = &mut project.agents[0];
        chief.push(Who::From("lead:web".into()), "Done");
        chief.push(Who::Agent, "Good.");
        assert_eq!(target(&project, &project.agents[0], None), None);
    }

    #[test]
    fn the_orchestrator_retries_in_the_thread_on_screen() {
        let mut project = project();
        let card = project.cards[0].id;
        let chief = &mut project.agents[0];
        chief.push(Who::User, "In general");
        chief.push(Who::Agent, "General answer");
        chief.push(Who::User, "About the card");
        chief.push(Who::Agent, "Card answer");
        for entry in &mut chief.transcript[2..] {
            entry.thread = Thread::Card(card);
        }
        let general = chief.transcript[1].id;
        let on_card = chief.transcript[3].id;
        let at = |thread| target(&project, &project.agents[0], Some(thread)).map(|t| t.answer);
        assert_eq!(at(Thread::General), Some(general));
        assert_eq!(at(Thread::Card(card)), Some(on_card));
        // What the agent is told goes to the turn of that thread.
        for thread in [Thread::General, Thread::Card(card)] {
            assert_eq!(note_thread(&note(thread)), Some(thread));
            let chief = &project.agents[0];
            assert_eq!(
                crate::thread_brief::thread_of(&project, chief, &note(thread)),
                thread
            );
        }
        assert_eq!(note_thread("[from system] Something else"), None);
    }

    #[test]
    fn taking_sets_the_answer_aside_and_gives_the_message_with_its_quote() {
        let spec = ModelSpec::parse("codex:gpt-5").unwrap();
        let mut agent = Agent::new(
            1,
            "lead:web".into(),
            Role::Lead { repo: 0 },
            spec,
            Default::default(),
        );
        let sent = crate::quote::with_quote("Do that", "Use the old form");
        agent.push(Who::User, sent.clone());
        agent.push(Who::Agent, "Done.");
        let mut project = project();
        project.agents = vec![agent];
        let found = target(&project, &project.agents[0], None).unwrap();
        let agent = &mut project.agents[0];
        let (text, thread) = take(agent, found).unwrap();
        assert_eq!((text.as_str(), thread), (sent.as_str(), Thread::General));
        assert!(agent.transcript[1].replaced);
        assert_eq!(agent.notes, [note(Thread::General)]);
        // Set aside, it is not the last answer any more.
        assert_eq!(target(&project, &project.agents[0], None), None);
    }

    #[test]
    fn a_retried_turn_does_not_note_a_decision_twice() {
        use crate::thread_brief::{note as decide, note_from};
        let mut project = project();
        project.decisions.clear();
        let chief = &mut project.agents[0];
        chief.push(Who::User, "Which database?");
        chief.push(Who::Agent, "Postgres.");
        let found = target(&project, &project.agents[0], None).unwrap();
        decide(&mut project, None, "Use Postgres").unwrap();
        decide(&mut project, None, "Cache in Redis").unwrap();
        let chief = &mut project.agents[0];
        assert!(!retried_turn(chief));
        let (text, _) = take(chief, found).unwrap();
        chief.push(Who::User, text);
        chief.turn_user_entry = chief.transcript.last().map(|e| e.id);
        assert!(retried_turn(chief));
        let again = retried_turn(&project.agents[0]);
        note_from(&mut project, None, "Use Postgres", again).unwrap();
        assert_eq!(project.decisions, ["Use Postgres", "Cache in Redis"]);
        // Any other turn may go back to an earlier decision.
        decide(&mut project, None, "Use Postgres").unwrap();
        assert_eq!(project.decisions.len(), 3);
    }
}
