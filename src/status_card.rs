//! The orchestrator's status report: a few structured lines that the app
//! draws as one card, in place of a paragraph in the chat.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::model::{Agent, Who};

/// Reports closer together than this become one card.
const MERGE_WITHIN: u64 = 60;
/// The most lines one card holds; the newest stay.
const MOST_ITEMS: usize = 12;
/// What the card shows: at most this many words and characters.
pub const HEADLINE: (usize, usize) = (10, 80);
pub const TITLE: (usize, usize) = (8, 60);
/// What is kept of a field. A longer headline or title shows in Details.
const MOST_CHARS: usize = 200;
const MOST_LINK_CHARS: usize = 24;
const NOTE: (usize, usize) = (30, 240);
/// The notes of merged reports together; the oldest go first.
const MOST_NOTE_CHARS: usize = 600;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    Done,
    Started,
    Blocked,
    NeedsYou,
    Info,
}

impl Mark {
    fn word(self) -> &'static str {
        match self {
            Mark::Done => "Done",
            Mark::Started => "Started",
            Mark::Blocked => "Blocked",
            Mark::NeedsYou => "Needs you",
            Mark::Info => "Info",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Line {
    pub state: Mark,
    pub title: String,
    /// The issue or pull request, such as "#12".
    #[serde(default, rename = "ref", deserialize_with = "text_or_number")]
    pub link: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Report {
    pub headline: String,
    #[serde(default)]
    pub items: Vec<Line>,
    #[serde(default)]
    pub note: String,
}

fn text_or_number<'de, D: Deserializer<'de>>(from: D) -> Result<String, D::Error> {
    Ok(match Value::deserialize(from)? {
        Value::String(text) => text,
        Value::Number(number) => format!("#{number}"),
        _ => String::new(),
    })
}

/// `text` cut to a number of words and characters, and whether it was cut.
pub fn short(text: &str, (words, chars): (usize, usize)) -> (String, bool) {
    let mut all = text.split_whitespace();
    let kept: Vec<&str> = all.by_ref().take(words).collect();
    let mut cut = all.next().is_some();
    let mut line = kept.join(" ");
    if let Some((end, _)) = line.char_indices().nth(chars) {
        line.truncate(end);
        cut = true;
    }
    if cut {
        line.push('…');
    }
    (line, cut)
}

impl Report {
    /// What the Details fold holds: the note, and every line the card had to
    /// cut, in full.
    pub fn details(&self) -> Vec<&str> {
        let long = |text: &str, most| short(text, most).1;
        let mut all = Vec::new();
        if long(&self.headline, HEADLINE) {
            all.push(self.headline.as_str());
        }
        all.extend(
            self.items
                .iter()
                .filter(|line| long(&line.title, TITLE))
                .map(|line| line.title.as_str()),
        );
        if !self.note.trim().is_empty() {
            all.push(self.note.trim());
        }
        all
    }

    /// The card as plain text, for copying and for the small views.
    fn plain(&self) -> String {
        let mut all = vec![self.headline.clone()];
        for line in &self.items {
            let link = if line.link.is_empty() {
                String::new()
            } else {
                format!(" ({})", line.link)
            };
            all.push(format!(
                "- {}: {}{link}",
                line.state.word(),
                short(&line.title, TITLE).0
            ));
        }
        if !self.note.is_empty() {
            all.push(self.note.clone());
        }
        all.join("\n")
    }

    /// Cuts every field, so no report makes the chat or the saved file big.
    fn cap(&mut self) {
        let chars = |text: &mut String, most| {
            if let Some((end, _)) = text.char_indices().nth(most) {
                text.truncate(end);
            }
        };
        chars(&mut self.headline, MOST_CHARS);
        for line in &mut self.items {
            chars(&mut line.title, MOST_CHARS);
            chars(&mut line.link, MOST_LINK_CHARS);
        }
        self.note = short(&self.note, NOTE).0;
        let over = self.items.len().saturating_sub(MOST_ITEMS);
        self.items.drain(..over);
    }

    /// Takes in a newer report. A line about the same thing is replaced.
    fn merge(&mut self, newer: Report) {
        self.headline = newer.headline;
        for mut line in newer.items {
            // The same ref, or the same title when one of the two has no ref.
            let by_link = self
                .items
                .iter()
                .position(|old| !line.link.is_empty() && old.link == line.link);
            let same = by_link.or_else(|| {
                self.items.iter().position(|old| {
                    old.title == line.title && (old.link.is_empty() || line.link.is_empty())
                })
            });
            match same {
                Some(at) => {
                    if line.link.is_empty() {
                        line.link = std::mem::take(&mut self.items[at].link);
                    }
                    self.items[at] = line;
                }
                None => self.items.push(line),
            }
        }
        if !newer.note.is_empty() && !self.note.contains(&newer.note) {
            if !self.note.is_empty() {
                self.note.push('\n');
            }
            self.note.push_str(&newer.note);
        }
        while self.note.chars().count() > MOST_NOTE_CHARS
            && let Some((_, rest)) = self.note.split_once('\n')
        {
            self.note = rest.to_owned();
        }
        let over = self.items.len().saturating_sub(MOST_ITEMS);
        self.items.drain(..over);
    }
}

/// Puts the report in the agent's chat: as a new card, or into the card of
/// the last minute if the user said nothing since.
pub fn add(agent: &mut Agent, mut report: Report, now: u64) -> Result<(), &'static str> {
    if report.headline.trim().is_empty() {
        return Err("A status report needs a headline.");
    }
    report.cap();
    let recent = agent
        .transcript
        .iter_mut()
        .rev()
        .take_while(|entry| entry.who != Who::User)
        .find(|entry| entry.report.is_some())
        .filter(|entry| now.saturating_sub(entry.at) < MERGE_WITHIN);
    if let Some(entry) = recent
        && let Some(card) = &mut entry.report
    {
        card.merge(report);
        entry.text = card.plain();
        return Ok(());
    }
    agent.push(Who::Agent, report.plain());
    if let Some(entry) = agent.transcript.last_mut() {
        entry.at = now;
        entry.report = Some(report);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{self, Action};

    fn read(json: &str) -> Report {
        let (mut actions, errors) = actions::parse(&format!("```sugento\n[{json}]\n```"));
        assert!(errors.is_empty(), "{errors:?}");
        match actions.remove(0) {
            Action::StatusReport(report) => report,
            other => panic!("{other:?}"),
        }
    }

    fn chief() -> Agent {
        let mut agent = crate::demo::state().projects.remove(0).agents.remove(0);
        agent.transcript.clear();
        agent
    }

    fn report(headline: &str, link: &str, state: Mark) -> Report {
        Report {
            headline: headline.into(),
            items: vec![Line {
                state,
                title: format!("Task {link}"),
                link: link.into(),
            }],
            note: String::new(),
        }
    }

    #[test]
    fn the_action_is_read_with_numbers_as_refs() {
        let report = read(
            r##"{"do":"status_report","headline":"Two done","items":[{"state":"done","title":"Page","ref":12},{"state":"needs_you","title":"Key","ref":"PR 3"},{"state":"info","title":"x"}]}"##,
        );
        let links: Vec<&str> = report.items.iter().map(|l| l.link.as_str()).collect();
        assert_eq!(links, ["#12", "PR 3", ""]);
        assert_eq!(report.items[1].state, Mark::NeedsYou);
    }

    #[test]
    fn long_lines_are_cut_and_kept_in_the_details() {
        let long = "one two three four five six seven eight nine ten eleven";
        let mut card = report(long, "#1", Mark::Done);
        assert_eq!(
            short(long, HEADLINE).0,
            "one two three four five six seven eight nine ten…"
        );
        assert_eq!(card.details(), [long]);
        card.headline = "Short".into();
        assert!(card.details().is_empty());
        card.note = "Why it waits.".into();
        assert_eq!(card.details(), ["Why it waits."]);
    }

    #[test]
    fn a_word_without_spaces_and_a_long_ref_are_cut_by_characters() {
        // Two bytes each: a cut between bytes would panic.
        let long = "é".repeat(1000);
        let (shown, cut) = short(&long, TITLE);
        assert!(cut);
        assert_eq!(shown.chars().count(), TITLE.1 + 1);
        let mut agent = chief();
        let mut sent = report(&long, &long, Mark::Done);
        sent.items[0].title = long.clone();
        add(&mut agent, sent, 100).unwrap();
        let card = agent.transcript[0].report.as_ref().unwrap();
        assert_eq!(card.headline.chars().count(), MOST_CHARS);
        assert_eq!(card.items[0].title.chars().count(), MOST_CHARS);
        assert_eq!(card.items[0].link.chars().count(), MOST_LINK_CHARS);
    }

    #[test]
    fn one_note_and_merged_notes_are_capped() {
        let mut agent = chief();
        for at in 0..20 {
            let mut sent = report("News", "#1", Mark::Info);
            sent.note = format!("{at} {}", "word ".repeat(100));
            add(&mut agent, sent, 100 + at).unwrap();
            let note = &agent.transcript[0].report.as_ref().unwrap().note;
            assert!(note.chars().count() <= MOST_NOTE_CHARS);
            // The newest note stays, cut to its own cap.
            let newest = note.lines().last().unwrap();
            assert!(newest.starts_with(&format!("{at} word")));
            assert_eq!(newest.split_whitespace().count(), NOTE.0);
        }
        assert_eq!(agent.transcript.len(), 1);
    }

    #[test]
    fn a_ref_that_comes_or_goes_does_not_double_a_line() {
        let mut agent = chief();
        let sent = |link: &str, state| {
            let mut sent = report("News", link, state);
            sent.items[0].title = "Page".into();
            sent
        };
        add(&mut agent, sent("", Mark::Started), 100).unwrap();
        add(&mut agent, sent("#12", Mark::Blocked), 101).unwrap();
        add(&mut agent, sent("", Mark::Done), 102).unwrap();
        let card = agent.transcript[0].report.as_ref().unwrap();
        assert_eq!(card.items.len(), 1);
        assert_eq!(card.items[0].link, "#12");
        assert_eq!(card.items[0].state, Mark::Done);
        // Two refs are two things, even with one title.
        add(&mut agent, sent("#13", Mark::Done), 103).unwrap();
        assert_eq!(agent.transcript[0].report.as_ref().unwrap().items.len(), 2);
    }

    #[test]
    fn reports_within_a_minute_are_one_card() {
        let mut agent = chief();
        add(&mut agent, report("First", "#1", Mark::Started), 100).unwrap();
        agent.push(Who::From("lead:web".into()), "More news");
        add(&mut agent, report("Second", "#2", Mark::Done), 130).unwrap();
        add(&mut agent, report("Third", "#1", Mark::Done), 159).unwrap();
        let cards: Vec<_> = agent
            .transcript
            .iter()
            .filter_map(|e| e.report.as_ref())
            .collect();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].headline, "Third");
        assert_eq!(cards[0].items.len(), 2);
        assert_eq!(cards[0].items[0].state, Mark::Done);
        assert!(
            agent.transcript[0]
                .text
                .starts_with("Third\n- Done: Task #1")
        );
        // A minute after the first one: a new card.
        add(&mut agent, report("Later", "#3", Mark::Done), 160).unwrap();
        // The user spoke: a new card, however soon.
        agent.push(Who::User, "And now?");
        add(&mut agent, report("Answer", "#4", Mark::Info), 161).unwrap();
        let count = agent
            .transcript
            .iter()
            .filter(|e| e.report.is_some())
            .count();
        assert_eq!(count, 3);
        assert!(add(&mut agent, report(" ", "", Mark::Info), 162).is_err());
    }
}
