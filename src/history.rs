//! What the user sent in a chat (#18): Up and Down in the message box walk it,
//! and Edit on the last message puts it back in the box.
//!
//! Each chat has its own history: a worker's or lead's chat, and each thread
//! of the orchestrator (General, or a card's). Nothing here removes a message:
//! a recalled or edited message is a copy in the box, and the original stays
//! in the chat.
//!
//! Edit and Retry (#34) do not get in each other's way. Edit never changes an
//! answer; Retry never touches the box. Both may show at once on the last
//! pair (Retry sends the same words again, Edit lets you change them first),
//! and once an edited message is sent it is the newest, so Retry moves to its
//! answer and Edit to the new message.

use crate::model::{Agent, Entry, Project, Thread, Who};
use crate::paste;
use crate::quote;

/// A message the user sent, taken apart the way it went out.
#[derive(Debug, PartialEq, Eq)]
pub struct Parts<'a> {
    pub words: &'a str,
    /// The quoted words that came with it.
    pub quote: Option<String>,
    /// The saved files of its images.
    pub images: Vec<&'a str>,
}

/// A sent message's words, its quote and its images. The agent got the quote
/// on top and the image lines at the end (see `Message::Send`).
pub fn parts(text: &str) -> Parts<'_> {
    let (words, images) = paste::split_attached(text);
    let (quote, words) = quote::split_quote(words);
    Parts {
        words: words.trim(),
        quote,
        images,
    }
}

/// The user's messages in the chat on screen, newest first. `thread` keeps
/// the orchestrator to the thread on screen; other agents have one chat.
pub fn sent<'a>(
    project: &'a Project,
    agent: &'a Agent,
    thread: Option<Thread>,
) -> impl Iterator<Item = &'a Entry> {
    let homes = project.homes();
    agent
        .transcript
        .iter()
        .rev()
        .filter(|entry| entry.who == Who::User)
        .filter(move |entry| thread.is_none_or(|thread| homes.of(entry.thread) == thread))
}

/// The words Up brings back, newest first, each only once. A message with no
/// words (only images) has nothing to bring back.
pub fn said(project: &Project, agent: &Agent, thread: Option<Thread>) -> Vec<String> {
    let mut said: Vec<String> = Vec::new();
    for entry in sent(project, agent, thread) {
        let words = parts(&entry.text).words;
        if !words.is_empty() && !said.iter().any(|old| old == words) {
            said.push(words.to_owned());
        }
    }
    said
}

/// The message Edit is offered on: the user's newest in the chat on screen,
/// by its entry id.
pub fn last(project: &Project, agent: &Agent, thread: Option<Thread>) -> Option<u64> {
    sent(project, agent, thread).next().map(|entry| entry.id)
}

/// Where Up and Down are in the history: which message the box shows, and
/// what the box held before the first Up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Walk {
    /// The place in `said`, 0 being the newest.
    pub at: usize,
    /// The words the box was given.
    pub shown: String,
    /// What the box held before (blank), brought back by Down past the newest.
    pub draft: String,
}

/// What Up (`older`) or Down puts in the box, and the walk after it. `None`
/// leaves the box and its keys alone: only a blank box, or one that still
/// holds a message the walk gave it, is replaced, so words being written are
/// never thrown away and Up in a message only moves the cursor.
pub fn step(
    said: &[String],
    walk: Option<&Walk>,
    now: &str,
    older: bool,
) -> Option<(String, Option<Walk>)> {
    let kept = walk.filter(|walk| walk.shown == now && said.get(walk.at) == Some(&walk.shown));
    let (at, draft) = match kept {
        Some(walk) => (Some(walk.at), walk.draft.clone()),
        None if now.trim().is_empty() => (None, now.to_owned()),
        // A message as it was sent, put there another way (a chat left and
        // come back to): the walk goes on from it.
        None => (
            Some(said.iter().position(|words| words == now)?),
            String::new(),
        ),
    };
    let to = match (at, older) {
        (None, true) => 0,
        (Some(at), true) => at + 1,
        (None, false) => return None,
        (Some(0), false) => return Some((draft, None)),
        (Some(at), false) => at - 1,
    };
    let shown = said.get(to)?.clone();
    let walk = Walk {
        at: to,
        shown: shown.clone(),
        draft,
    };
    Some((shown, Some(walk)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> Project {
        let mut project = crate::demo::state().projects.remove(0);
        project.agents.truncate(1);
        project.agents[0].transcript.clear();
        project
    }

    #[test]
    fn a_message_comes_apart_into_words_quote_and_images() {
        let sent = quote::with_quote("And then?", "First the form");
        let sent = paste::with_images(&sent, &["/data/images/a.png".into()]);
        let found = parts(&sent);
        assert_eq!(found.words, "And then?");
        assert_eq!(found.quote.as_deref(), Some("First the form"));
        assert_eq!(found.images, ["/data/images/a.png"]);
        assert_eq!(
            parts("plain"),
            Parts {
                words: "plain",
                quote: None,
                images: Vec::new()
            }
        );
    }

    #[test]
    fn each_thread_of_the_orchestrator_has_its_own_history() {
        let mut project = project();
        let card = project.cards[0].id;
        let chief = &mut project.agents[0];
        chief.push(Who::User, "general one");
        chief.push(Who::Agent, "ok");
        chief.push(Who::User, "about the card");
        chief.push(Who::User, "general one");
        chief.transcript[2].thread = Thread::Card(card);
        let at = |thread| said(&project, &project.agents[0], Some(thread));
        assert_eq!(at(Thread::General), ["general one"]);
        assert_eq!(at(Thread::Card(card)), ["about the card"]);
        // A worker has one chat: everything, newest first, once each.
        assert_eq!(
            said(&project, &project.agents[0], None),
            ["general one", "about the card"]
        );
        // Edit is on the newest message of the chat on screen.
        let id = |at: usize| project.agents[0].transcript[at].id;
        assert_eq!(
            last(&project, &project.agents[0], Some(Thread::General)),
            Some(id(3))
        );
        assert_eq!(
            last(&project, &project.agents[0], Some(Thread::Card(card))),
            Some(id(2))
        );
    }

    #[test]
    fn what_was_sent_is_brought_back_as_words_only() {
        let mut project = project();
        let chief = &mut project.agents[0];
        chief.push(Who::User, quote::with_quote("Do that", "the old form"));
        chief.push(Who::User, paste::with_images("", &["/x/a.png".into()]));
        assert_eq!(said(&project, &project.agents[0], None), ["Do that"]);
    }

    fn walk(
        said: &[&str],
        now: &str,
        at: Option<&Walk>,
        older: bool,
    ) -> Option<(String, Option<Walk>)> {
        let said: Vec<String> = said.iter().map(|words| (*words).to_owned()).collect();
        step(&said, at, now, older)
    }

    #[test]
    fn up_and_down_go_back_and_forth_and_the_draft_comes_back() {
        let said = ["third", "second", "first"];
        // A blank box is the draft: it comes back past the newest.
        let (words, one) = walk(&said, "  ", None, true).unwrap();
        assert_eq!(words, "third");
        let (words, two) = walk(&said, &words, one.as_ref(), true).unwrap();
        assert_eq!(words, "second");
        let (words, three) = walk(&said, &words, two.as_ref(), true).unwrap();
        assert_eq!(words, "first");
        // The oldest stays.
        assert_eq!(walk(&said, &words, three.as_ref(), true), None);
        let (words, two) = walk(&said, &words, three.as_ref(), false).unwrap();
        assert_eq!(words, "second");
        let (words, one) = walk(&said, &words, two.as_ref(), false).unwrap();
        assert_eq!(words, "third");
        let (words, rest) = walk(&said, &words, one.as_ref(), false).unwrap();
        assert_eq!((words.as_str(), rest), ("  ", None));
        // Down with nothing recalled does nothing.
        assert_eq!(walk(&said, "  ", None, false), None);
    }

    #[test]
    fn up_leaves_words_being_written_alone() {
        let said = ["third", "second"];
        assert_eq!(walk(&said, "half typed", None, true), None);
        assert_eq!(walk(&said, "half typed\nmore", None, true), None);
        // Words changed after a recall are the user's again.
        let (words, one) = walk(&said, "", None, true).unwrap();
        assert_eq!(walk(&said, &format!("{words}!"), one.as_ref(), true), None);
        assert_eq!(walk(&said, &format!("{words}!"), one.as_ref(), false), None);
        // No history: nothing to bring back.
        assert_eq!(walk(&[], "", None, true), None);
    }

    #[test]
    fn a_message_put_in_the_box_another_way_continues_the_walk() {
        let said = ["third", "second", "first"];
        let (words, rest) = walk(&said, "second", None, true).unwrap();
        assert_eq!(
            (words.as_str(), rest.map(|walk| walk.at)),
            ("first", Some(2))
        );
        let (words, _) = walk(&said, "second", None, false).unwrap();
        assert_eq!(words, "third");
    }

    #[test]
    fn arabic_words_walk_like_any_other() {
        let said = ["شكرا جزيلا", "مرحبا\nبالعالم"];
        let (words, one) = walk(&said, "", None, true).unwrap();
        assert_eq!(words, "شكرا جزيلا");
        let (words, _) = walk(&said, &words, one.as_ref(), true).unwrap();
        assert_eq!(words, "مرحبا\nبالعالم");
        let sent = quote::with_quote("نعم", "مرحبا");
        let found = parts(&sent);
        assert_eq!(
            (found.words, found.quote.as_deref()),
            ("نعم", Some("مرحبا"))
        );
    }
}
