//! What the chat shows of a transcript: steps in plain words and where a long
//! reply is cut.

/// A reply with more lines than this is folded...
const LONG: usize = 40;
/// ...to this many, so that "Show more" is never about a line or two.
const FIRST: usize = 30;

/// Set in the key of a folded turn, next to the keys of runs of steps.
pub const TURN: usize = 1 << 20;
/// Set in the key of a long reply the user opened.
pub const MORE: usize = 1 << 21;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
