//! What the chat shows of a transcript: steps in plain words, which parts of
//! a finished turn fold away, and where a long reply is cut.

use crate::model::{Entry, Who};

/// A reply with more lines than this is folded...
const LONG: usize = 40;
/// ...to this many, so that "Show more" is never about a line or two.
const FIRST: usize = 30;

/// Set in the key of a folded turn, next to the keys of runs of steps.
pub const TURN: usize = 1 << 20;
/// Set in the key of a long reply the user opened.
pub const MORE: usize = 1 << 21;
/// Set in the key of an earlier (replaced) answer the user opened.
pub const EARLIER: usize = 1 << 22;

/// What a message's Copy button puts on the clipboard: all of its words,
/// folded or not.
pub fn copy_text(entry: &Entry) -> &str {
    match &entry.question {
        Some(_) => crate::question::text(entry),
        None => &entry.text,
    }
}

/// The first part of a long reply; `None` when all of it is shown.
pub fn cut(text: &str) -> Option<&str> {
    if text.lines().count() <= LONG {
        return None;
    }
    let (end, _) = text.match_indices('\n').nth(FIRST - 1)?;
    Some(text[..end].trim_end())
}

/// What each kind of step is called: while it runs, once done, and after
/// "Tried to".
const VERBS: [(&str, &str, &str); 4] = [
    ("Reading ", "Read ", "read "),
    ("Editing ", "Edited ", "edit "),
    ("Running ", "Ran ", "run "),
    ("Searching ", "Searched ", "search "),
];

/// A finished step in plain words: "Read main.rs", "Tried to run cargo test".
pub fn plain(step: &str, failed: bool) -> String {
    for (doing, did, tried) in VERBS {
        if let Some(target) = step.strip_prefix(doing) {
            return if failed {
                format!("Tried to {tried}{target}")
            } else {
                format!("{did}{target}")
            };
        }
    }
    if failed {
        format!("Tried to use {step}")
    } else {
        step.to_owned()
    }
}

/// A run of steps as one line: "Read 3 files and edited 1 file".
pub fn summary<'a>(steps: impl IntoIterator<Item = &'a str>) -> String {
    let (mut read, mut edited) = (Vec::new(), Vec::new());
    let (mut commands, mut searches, mut other) = (0, 0, 0);
    for step in steps {
        if let Some(file) = step.strip_prefix("Reading ") {
            if !read.contains(&file) {
                read.push(file);
            }
        } else if let Some(file) = step.strip_prefix("Editing ") {
            if !edited.contains(&file) {
                edited.push(file);
            }
        } else if step.starts_with("Running ") {
            commands += 1;
        } else if step.starts_with("Searching ") {
            searches += 1;
        } else {
            other += 1;
        }
    }
    let some = |count: usize, verb: &str, noun: &str| {
        let ending = match count {
            1 => "",
            _ if noun.ends_with("ch") => "es",
            _ => "s",
        };
        (count > 0).then(|| format!("{verb} {count} {noun}{ending}"))
    };
    let parts: Vec<String> = [
        some(read.len(), "read", "file"),
        some(edited.len(), "edited", "file"),
        some(commands, "ran", "command"),
        some(searches, "did", "search"),
        some(other, "used", "tool"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let line = match parts.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => parts.concat(),
    };
    let mut letters = line.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => line,
    }
}

/// For each entry, the fold it is hidden in, named by the fold's first entry.
///
/// A turn runs from one message to the agent to the next. Once it is over,
/// only its last answer stays, with whatever the user may need: replies that
/// asked the app to do something, questions to the user, and the app's own
/// notes. Entries from
/// `running_since` on belong to the turn that runs now and never fold.
pub fn folds(entries: &[Entry], running_since: Option<u64>) -> Vec<Option<usize>> {
    let mut folds = vec![None; entries.len()];
    let message = |entry: &Entry| matches!(entry.who, Who::User | Who::From(_));
    let mut from = 0;
    while from < entries.len() {
        let end = entries[from + 1..]
            .iter()
            .position(message)
            .map_or(entries.len(), |at| from + 1 + at);
        let over = |entry: &Entry| running_since.is_none_or(|since| entry.at < since);
        let said = |at: usize| {
            let entry = &entries[at];
            entry.who == Who::Agent && !entry.text.is_empty() && entry.question.is_none()
        };
        // A status card is the answer only when there are no other words.
        let answer = (from..end)
            .rev()
            .find(|&at| said(at) && entries[at].report.is_none())
            .or_else(|| (from..end).rev().find(|&at| said(at)));
        if let Some(answer) = answer.filter(|_| entries[from..end].iter().all(over)) {
            let mut first = None;
            for at in from..answer {
                let entry = &entries[at];
                let hidden = match entry.who {
                    Who::Tool => true,
                    Who::Agent => {
                        entry.chips.is_empty() && entry.question.is_none() && entry.report.is_none()
                    }
                    _ => false,
                };
                if hidden {
                    folds[at] = Some(*first.get_or_insert(at));
                }
            }
        }
        from = end;
    }
    folds
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(who: Who, text: &str, at: u64) -> Entry {
        Entry {
            id: 0,
            who,
            text: text.to_owned(),
            at,
            chips: Vec::new(),
            question: None,
            repo_line: None,
            report: None,
            mail: None,
            reply_to: None,
            thread: Default::default(),
            moved_to: None,
            replaced: false,
            changes: None,
        }
    }

    #[test]
    fn a_long_reply_is_cut_after_the_first_lines() {
        let lines = |count: usize| {
            (1..=count)
                .map(|n| format!("line {n}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(cut(&lines(LONG)), None);
        assert_eq!(cut(&lines(LONG + 1)), Some(lines(FIRST).as_str()));
    }

    #[test]
    fn a_copy_button_copies_the_whole_message() {
        let long = "**a**\n".repeat(LONG * 2);
        assert_eq!(copy_text(&entry(Who::Agent, &long, 1)), long);
        assert_eq!(copy_text(&entry(Who::User, "hi", 1)), "hi");
    }

    #[test]
    fn steps_read_as_plain_words() {
        assert_eq!(plain("Reading main.rs", false), "Read main.rs");
        assert_eq!(plain("Running cargo test", true), "Tried to run cargo test");
        assert_eq!(plain("WebFetch", false), "WebFetch");
        assert_eq!(
            summary(["Reading a", "Reading b", "Reading a", "Editing a"]),
            "Read 2 files and edited 1 file"
        );
        assert_eq!(
            summary(["Running x", "Searching the code", "Searching the code"]),
            "Ran 1 command and did 2 searches"
        );
    }

    #[test]
    fn a_question_never_folds_and_is_not_the_answer() {
        let mut entries = vec![
            entry(Who::User, "do it", 1),
            entry(Who::Tool, "Reading a", 1),
            entry(Who::Agent, "May I?", 1),
            entry(Who::Agent, "Done.", 1),
            entry(Who::Agent, "Which one?", 1),
        ];
        for at in [2, 4] {
            entries[at].question = Some(crate::question::Question {
                id: at as u64,
                options: Vec::new(),
                answer: crate::question::Answer::Pending,
            });
        }
        assert_eq!(folds(&entries, None), [None, Some(1), None, None, None]);
    }

    #[test]
    fn a_finished_turn_folds_to_its_answer() {
        let mut entries = vec![
            entry(Who::User, "do it", 1),
            entry(Who::Agent, "I will look.", 1),
            entry(Who::Tool, "Reading a", 1),
            entry(Who::Agent, "I told the lead.", 1),
            entry(Who::System, "A note.", 1),
            entry(Who::Agent, "Done.", 1),
            entry(Who::User, "again", 5),
            entry(Who::Tool, "Reading a", 5),
            entry(Who::Agent, "Still done.", 5),
        ];
        entries[3].chips = vec!["told lead:web".to_owned()];
        let one = Some(1);
        assert_eq!(
            folds(&entries, None),
            [None, one, one, None, None, None, None, Some(7), None]
        );
        // The turn that runs now stays open.
        assert_eq!(
            folds(&entries, Some(5)),
            [None, one, one, None, None, None, None, None, None]
        );
    }
}
