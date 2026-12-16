//! Quote-reply: the words a user quotes go to the agent as `> ` lines before
//! the user's own text, and the chat splits them off again to show a bar.

/// The most characters of a quote that go to the agent.
pub const LONGEST: usize = 600;

/// Whether `quote` is longer than what is sent.
pub fn is_cut(quote: &str) -> bool {
    quote.trim().chars().count() > LONGEST
}

/// The quote as sent: at most `LONGEST` characters, then an ellipsis.
fn cut(quote: &str) -> String {
    match quote.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", quote[..end].trim_end()),
        None => quote.to_owned(),
    }
}

/// The message the agent gets: each line of the quote behind `> `, a blank
/// line, then the text. An empty quote leaves the text alone.
pub fn with_quote(text: &str, quote: &str) -> String {
    let quote = quote.trim();
    if quote.is_empty() {
        return text.to_owned();
    }
    let quote = cut(quote);
    let lines = quote
        .lines()
        .map(|line| {
            if line.trim().is_empty() {
                ">".to_owned()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        lines
    } else {
        format!("{lines}\n\n{text}")
    }
}

/// Splits a sent message into its quoted words (without the `> `) and the
/// rest. A message that does not start with a `> ` line has no quote.
pub fn split_quote(words: &str) -> (Option<String>, &str) {
    let is_quote = |line: &str| line == ">" || line.starts_with("> ");
    if !words.lines().next().is_some_and(is_quote) {
        return (None, words);
    }
    let mut quote = Vec::new();
    let mut rest = words;
    while let Some(line) = rest.lines().next().filter(|line| is_quote(line)) {
        quote.push(line.strip_prefix("> ").unwrap_or(""));
        rest = rest[line.len()..].trim_start_matches(['\r', '\n']);
        if rest.is_empty() {
            break;
        }
    }
    (Some(quote.join("\n")), rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quote_comes_before_the_text_as_quote_lines() {
        assert_eq!(with_quote("Yes", "one\ntwo"), "> one\n> two\n\nYes");
        assert_eq!(with_quote("Yes", ""), "Yes");
        assert_eq!(with_quote("", "one"), "> one");
        assert_eq!(with_quote("Yes", "a\n\nb"), "> a\n>\n> b\n\nYes");
    }

    #[test]
    fn a_long_quote_is_cut_with_an_ellipsis() {
        let long = "word ".repeat(300);
        assert!(is_cut(&long));
        let sent = with_quote("Yes", &long);
        let quote = split_quote(&sent).0.unwrap();
        assert!((LONGEST - 5..=LONGEST + 1).contains(&quote.chars().count()));
        assert!(quote.ends_with('…'));
        assert!(!is_cut(&"a".repeat(LONGEST)));
        assert_eq!(
            split_quote(&with_quote("", &"a".repeat(LONGEST)))
                .0
                .unwrap()
                .len(),
            LONGEST
        );
    }

    #[test]
    fn a_quote_of_exactly_the_longest_length_is_not_cut() {
        let exact = "é".repeat(LONGEST);
        assert!(!is_cut(&exact));
        assert_eq!(cut(&exact), exact);

        let longer = "é".repeat(LONGEST + 1);
        assert!(is_cut(&longer));
        assert_eq!(cut(&longer), format!("{exact}…"));
    }

    #[test]
    fn an_arabic_quote_is_cut_on_a_character_not_a_byte() {
        let long = "مرحبا بالعالم ".repeat(100);
        let sent = with_quote("نعم", &long);
        let quote = split_quote(&sent).0.unwrap();
        assert!((LONGEST - 5..=LONGEST + 1).contains(&quote.chars().count()));
        assert!(quote.ends_with('…'));
        assert!(sent.ends_with("نعم"));
    }

    #[test]
    fn a_sent_quote_is_split_off_again() {
        for (quote, text) in [("one\ntwo", "Yes"), ("a\n\nb", "Yes\nmore"), ("one", "")] {
            let sent = with_quote(text, quote);
            assert_eq!(split_quote(&sent), (Some(quote.to_owned()), text));
        }
        assert_eq!(split_quote("No quote"), (None, "No quote"));
        assert_eq!(split_quote("a > b"), (None, "a > b"));
    }
}
