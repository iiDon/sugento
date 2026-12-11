//! A question an agent asked the user, kept on its chat entry.
//!
//! It is pending until the user answers or it is cancelled, then it stays in
//! the chat as a receipt. The first change wins.

use serde::{Deserialize, Serialize};

use crate::model::{Agent, Entry, Project, Who};
use crate::status::{self, Facts, State};

/// How a question's chat entry starts; `status` finds questions by it.
pub const PREFIX: &str = "Needs you: ";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub id: u64,
    /// The fixed answers the agent offered, if any.
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub answer: Answer,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub enum Answer {
    #[default]
    Pending,
    Answered(String),
    Cancelled,
}

/// One button of a pending question.
#[derive(Debug, PartialEq, Eq)]
pub struct Choice {
    /// On the button, and on the receipt.
    pub label: String,
    /// What the agent is told.
    pub reply: String,
}

/// The buttons for a question: the agent's own options, Allow and Deny for a
/// yes/no question, or none, when the user has to type a reply.
pub fn choices(text: &str, options: &[String]) -> Vec<Choice> {
    let choice = |label: &str, reply: &str| Choice {
        label: label.to_owned(),
        reply: reply.to_owned(),
    };
    if !options.is_empty() {
        return options.iter().map(|o| choice(o, o)).collect();
    }
    let facts = Facts {
        question: Some(text),
        ..Facts::default()
    };
    match status::derive(&facts) {
        State::NeedsAnswer { yes_no: true, .. } => vec![
            choice("Allow", "Yes, go ahead."),
            choice(
                "Deny",
                "No, do not do that. Find another way, or stop and report.",
            ),
        ],
        _ => Vec::new(),
    }
}

/// The text of a question entry, without its marker.
pub fn text(entry: &Entry) -> &str {
    entry.text.strip_prefix(PREFIX).unwrap_or(&entry.text)
}

/// How many questions one agent may ask in `ASK_WINDOW` seconds.
const ASK_LIMIT: usize = 3;
const ASK_WINDOW: u64 = 600;

/// Is it a question that can be shown: not empty, not endless?
pub fn fits(text: &str, options: &[String]) -> Result<(), &'static str> {
    if text.is_empty() {
        return Err("The question is empty.");
    }
    let long = |option: &String| option.chars().count() > 200;
    if text.chars().count() > 4000 || options.len() > 8 || options.iter().any(long) {
        return Err("Too long: at most 4000 characters and 8 options of 200 each.");
    }
    Ok(())
}

/// May the agent ask this now? So it cannot flood the user.
pub fn allowed(agent: &Agent, new: &str, now: u64) -> Result<(), &'static str> {
    if pending(agent).is_some_and(|(entry, _)| text(entry) == new) {
        return Err("You already asked that. The answer will arrive as a message.");
    }
    let lately = agent
        .transcript
        .iter()
        .filter(|e| e.question.is_some() && e.at + ASK_WINDOW > now)
        .count();
    if lately >= ASK_LIMIT {
        return Err("You asked 3 questions in 10 minutes. Wait for an answer.");
    }
    Ok(())
}

/// Writes a new question in the chat. An older one still open is cancelled:
/// only the newest can be answered.
pub fn ask(agent: &mut Agent, id: u64, text: &str, options: Vec<String>) {
    close(&mut agent.transcript, &Answer::Cancelled);
    agent.push(Who::Agent, format!("{PREFIX}{text}"));
    if let Some(entry) = agent.transcript.last_mut() {
        entry.question = Some(Question {
            id,
            options,
            answer: Answer::Pending,
        });
    }
}

/// The question that is waiting for an answer.
pub fn pending(agent: &Agent) -> Option<(&Entry, &Question)> {
    agent.transcript.iter().rev().find_map(|entry| {
        let question = entry.question.as_ref()?;
        (question.answer == Answer::Pending).then_some((entry, question))
    })
}

/// Answers whatever is open. False when nothing was.
pub fn answer(agent: &mut Agent, chosen: &str) -> bool {
    close(&mut agent.transcript, &Answer::Answered(chosen.to_owned()))
}

/// The turn was stopped or the task cancelled: nobody waits for an answer.
pub fn cancel(agent: &mut Agent) {
    if close(&mut agent.transcript, &Answer::Cancelled) {
        agent.needs_user = false;
    }
}

fn close(transcript: &mut [Entry], how: &Answer) -> bool {
    let mut closed = false;
    for question in transcript.iter_mut().filter_map(|e| e.question.as_mut()) {
        if question.answer == Answer::Pending {
            question.answer = how.clone();
            closed = true;
        }
    }
    closed
}

/// Gives a question saved by an older version its state, so it can still be
/// answered.
pub fn adopt(project: &mut Project) {
    for index in 0..project.agents.len() {
        let agent = &project.agents[index];
        if status::question(agent).is_none() {
            continue;
        }
        let found = agent
            .transcript
            .iter()
            .rposition(|e| e.who == Who::Agent && e.text.starts_with(PREFIX));
        let Some(at) = found.filter(|&at| agent.transcript[at].question.is_none()) else {
            continue;
        };
        let id = project.next();
        project.agents[index].transcript[at].question = Some(Question {
            id,
            options: Vec::new(),
            answer: Answer::Pending,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked() -> Agent {
        let mut project = crate::demo::state().projects.remove(0);
        let mut agent = project.agents.remove(0);
        agent.transcript.clear();
        agent.needs_user = true;
        ask(&mut agent, 1, "May I delete it?", Vec::new());
        agent
    }

    fn state(agent: &Agent) -> &Answer {
        &agent.transcript[0].question.as_ref().unwrap().answer
    }

    #[test]
    fn a_new_question_is_pending() {
        let agent = asked();
        assert_eq!(*state(&agent), Answer::Pending);
        assert_eq!(pending(&agent).unwrap().1.id, 1);
        assert_eq!(text(&agent.transcript[0]), "May I delete it?");
        assert_eq!(status::question(&agent), Some("May I delete it?"));
    }

    #[test]
    fn the_first_answer_wins() {
        let mut agent = asked();
        assert!(answer(&mut agent, "Allow"));
        assert!(!answer(&mut agent, "Deny"));
        cancel(&mut agent);
        assert_eq!(*state(&agent), Answer::Answered("Allow".into()));
        assert!(pending(&agent).is_none());
    }

    #[test]
    fn a_cancelled_question_takes_no_answer() {
        let mut agent = asked();
        cancel(&mut agent);
        assert!(!agent.needs_user);
        assert!(!answer(&mut agent, "Allow"));
        assert_eq!(*state(&agent), Answer::Cancelled);
    }

    #[test]
    fn a_newer_question_replaces_the_open_one() {
        let mut agent = asked();
        ask(&mut agent, 2, "Which one?", vec!["A".into()]);
        assert_eq!(*state(&agent), Answer::Cancelled);
        assert_eq!(pending(&agent).unwrap().1.id, 2);
    }

    #[test]
    fn buttons_match_the_question() {
        let labels = |text: &str, options: &[String]| {
            choices(text, options)
                .into_iter()
                .map(|c| c.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(labels("May I delete it?", &[]), ["Allow", "Deny"]);
        assert!(labels("Which amounts?", &[]).is_empty());
        let options = ["10".to_owned(), "20".to_owned()];
        assert_eq!(labels("Which amounts?", &options), ["10", "20"]);
    }

    #[test]
    fn an_old_pending_question_can_still_be_answered() {
        // As saved before questions had a state.
        let old: Entry =
            serde_json::from_str(r#"{"who":"Agent","text":"Needs you: May I?"}"#).unwrap();
        assert!(old.question.is_none());
        let mut project = crate::demo::state().projects.remove(0);
        let agent = &mut project.agents[0];
        agent.needs_user = true;
        agent.transcript = vec![old];
        let id = agent.id;
        adopt(&mut project);
        adopt(&mut project);
        let agent = project.agent_mut(id).unwrap();
        assert_eq!(pending(agent).unwrap().0.text, "Needs you: May I?");
        assert!(answer(agent, "Allow"));
    }
}
