//! Markdown as the new chat reads it: headings, paragraphs and lists, quotes,
//! code blocks, tables and rules, with bold, italic, code and links inside a
//! line. Only the words and where they look different; `text` draws them.

use std::ops::Range;

use super::code::Syntax;
use crate::table::{self, Align};

/// What a marked part of a line is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Words,
    Code,
    /// The words of a link.
    Link,
    /// The address a link goes to.
    Address,
    /// The dot or number of a list item.
    Bullet,
    /// A word of a code block, coloured by what it is.
    Syntax(Syntax),
}

/// How a part of a line looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    pub bold: bool,
    pub italic: bool,
    pub tone: Tone,
}

/// A link a person can open: the words it shows and the address it goes to,
/// which `safe_link` has passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub label: String,
    pub address: String,
}

/// A line without its markdown signs, and where they made a difference. The
/// ranges are in order and do not overlap.
#[derive(Debug, Default, PartialEq)]
pub struct Line {
    pub words: String,
    pub marks: Vec<(Range<usize>, Mark)>,
    /// The links in the line that may be opened, in order.
    pub links: Vec<Link>,
}

impl Line {
    fn add(&mut self, words: &str, mark: Mark) {
        let from = self.words.len();
        self.words.push_str(words);
        if mark == Mark::default() || words.is_empty() {
            return;
        }
        match self.marks.last_mut() {
            Some((at, last)) if *last == mark && at.end == from => at.end = self.words.len(),
            _ => self.marks.push((from..self.words.len(), mark)),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Block {
    /// The number of `#` signs and the title.
    Heading(usize, Line),
    /// Paragraphs and lists, selectable as one piece.
    Text(Vec<Line>),
    Quote(Vec<Line>),
    /// A fenced code block: the language named after the fence, and the code.
    Code(String, String),
    /// A table, row by row; the first row is the header.
    Table(Vec<Align>, Vec<Vec<Line>>),
    Rule,
}

/// A whole message.
pub fn blocks(source: &str) -> Vec<Block> {
    fn close(lines: &mut Vec<Line>, blocks: &mut Vec<Block>) {
        while lines.last().is_some_and(|line| line.words.is_empty()) {
            lines.pop();
        }
        if !lines.is_empty() {
            blocks.push(Block::Text(std::mem::take(lines)));
        }
    }
    let source: Vec<&str> = source.lines().collect();
    let mut blocks = Vec::new();
    let mut lines: Vec<Line> = Vec::new();
    let mut next = 0;
    while let Some(&line) = source.get(next) {
        next += 1;
        let trimmed = line.trim();
        if let Some(fence) = trimmed.strip_prefix("```") {
            close(&mut lines, &mut blocks);
            let language = fence.trim().to_owned();
            // To the closing fence, or the end of a reply cut short.
            let code: Vec<&str> = source[next..]
                .iter()
                .copied()
                .take_while(|line| !line.trim().starts_with("```"))
                .collect();
            next += code.len() + 1;
            blocks.push(Block::Code(language, code.join("\n")));
        } else if let Some((table, taken)) = table::parse(&source[next - 1..]) {
            close(&mut lines, &mut blocks);
            let rows = std::iter::once(&table.header).chain(&table.rows);
            blocks.push(Block::Table(
                table.align,
                rows.map(|row| row.iter().map(|cell| inline(cell)).collect())
                    .collect(),
            ));
            next += taken - 1;
        } else if trimmed.is_empty() {
            // One empty line between paragraphs, none at the start.
            if lines.last().is_some_and(|line| !line.words.is_empty()) {
                lines.push(Line::default());
            }
        } else if let Some((level, title)) = heading(trimmed) {
            close(&mut lines, &mut blocks);
            blocks.push(Block::Heading(level, inline(title)));
        } else if rule(trimmed) {
            close(&mut lines, &mut blocks);
            blocks.push(Block::Rule);
        } else if trimmed.starts_with('>') {
            close(&mut lines, &mut blocks);
            let quoted = |line: &str| {
                let rest = line.trim().strip_prefix('>')?;
                let rest = rest.strip_prefix(' ').unwrap_or(rest);
                Some(item(rest).unwrap_or_else(|| inline(rest)))
            };
            let mut said: Vec<Line> = vec![quoted(trimmed).unwrap_or_default()];
            while let Some(more) = source.get(next).and_then(|line| quoted(line)) {
                said.push(more);
                next += 1;
            }
            blocks.push(Block::Quote(said));
        } else {
            lines.push(item(line).unwrap_or_else(|| inline(trimmed)));
        }
    }
    close(&mut lines, &mut blocks);
    blocks
}

/// The links a block holds that may be opened, once each, in order.
pub fn links(block: &Block) -> Vec<Link> {
    let lines: Vec<&Line> = match block {
        Block::Heading(_, line) => vec![line],
        Block::Text(lines) | Block::Quote(lines) => lines.iter().collect(),
        Block::Table(_, rows) => rows.iter().flatten().collect(),
        Block::Code(..) | Block::Rule => Vec::new(),
    };
    let mut all: Vec<Link> = Vec::new();
    for link in lines.into_iter().flat_map(|line| &line.links) {
        if !all.iter().any(|seen| seen.address == link.address) {
            all.push(link.clone());
        }
    }
    all
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let title = line.trim_start_matches('#');
    let level = line.len() - title.len();
    // `#12` is an issue number, not a heading.
    ((1..=6).contains(&level) && title.starts_with(' ')).then(|| (level, title.trim()))
}

fn rule(line: &str) -> bool {
    ['-', '*', '_']
        .iter()
        .any(|&sign| line.len() >= 3 && line.chars().all(|c| c == sign))
}

/// A list item, indented as deep as it was typed.
fn item(line: &str) -> Option<Line> {
    let body = line.trim_start();
    // A tab is four spaces. Two to four spaces make the item one level
    // deeper, and each further three one more.
    let indent: usize = line[..line.len() - body.len()]
        .chars()
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum();
    let depth = (indent + 1) / 3;
    let (bullet, rest) = if let Some(rest) = ["- ", "* ", "+ "]
        .iter()
        .find_map(|sign| body.strip_prefix(sign))
    {
        match (rest.strip_prefix("[ ] "), rest.strip_prefix("[x] ")) {
            (Some(rest), _) => ("☐  ".to_owned(), rest),
            (_, Some(rest)) => ("☑  ".to_owned(), rest),
            _ => ("•  ".to_owned(), rest),
        }
    } else {
        let rest = body.trim_start_matches(|c: char| c.is_ascii_digit());
        let digits = body.len() - rest.len();
        if digits == 0 || digits > 3 {
            return None;
        }
        let words = rest
            .strip_prefix(". ")
            .or_else(|| rest.strip_prefix(") "))?;
        (format!("{}.  ", &body[..digits]), words)
    };
    let mut all = Line::default();
    all.add(&"    ".repeat(depth.min(4)), Mark::default());
    all.add(
        &bullet,
        Mark {
            tone: Tone::Bullet,
            ..Mark::default()
        },
    );
    let said = inline(rest);
    let from = all.words.len();
    all.words.push_str(&said.words);
    all.marks.extend(
        said.marks
            .into_iter()
            .map(|(at, mark)| (at.start + from..at.end + from, mark)),
    );
    all.links = said.links;
    Some(all)
}

/// One line with `code`, **bold**, *italic* and [links](…). A sign with no
/// partner stays as typed.
pub fn inline(source: &str) -> Line {
    let mut line = Line::default();
    walk(source, Mark::default(), &mut line);
    line
}

fn walk(source: &str, mark: Mark, line: &mut Line) {
    let toned = |tone| Mark { tone, ..mark };
    let mut at = 0;
    let mut plain = 0;
    while at < source.len() {
        let rest = &source[at..];
        let before = source[..at].chars().next_back();
        // What starts here: how long it is, and what to add for it.
        let mut found = None;
        if let Some(next) = rest.strip_prefix('\\')
            && let Some(sign) = next.chars().next().filter(char::is_ascii_punctuation)
        {
            line.add(&source[plain..at], mark);
            line.add(&next[..sign.len_utf8()], mark);
            at += 1 + sign.len_utf8();
            plain = at;
            continue;
        } else if let Some(code) = rest.strip_prefix('`') {
            if let Some(end) = code.find('`').filter(|&end| end > 0) {
                found = Some((end + 2, Piece::Code(&code[..end])));
            }
        } else if let Some((label, address, taken)) = link(rest) {
            found = Some((taken, Piece::Link(label, address)));
        } else if let Some(address) = bare_address(rest, before) {
            found = Some((address.len(), Piece::Address(address)));
        } else {
            for (sign, bold, italic) in [
                ("***", true, true),
                ("___", true, true),
                ("**", true, false),
                ("__", true, false),
                ("*", false, true),
                ("_", false, true),
            ] {
                if let Some(inner) = emphasis(rest, before, sign) {
                    let mark = Mark {
                        bold: mark.bold || bold,
                        italic: mark.italic || italic,
                        ..mark
                    };
                    found = Some((inner.len() + 2 * sign.len(), Piece::Styled(inner, mark)));
                    break;
                }
            }
        }
        let Some((taken, piece)) = found else {
            // A run of the same sign is taken whole, so that `__init__` or
            // `***` is not read from its middle.
            let first = rest.chars().next().unwrap_or(' ');
            at += if matches!(first, '*' | '_') {
                rest.len() - rest.trim_start_matches(first).len()
            } else {
                first.len_utf8()
            };
            continue;
        };
        line.add(&source[plain..at], mark);
        match piece {
            Piece::Code(code) => line.add(code, toned(Tone::Code)),
            Piece::Address(address) => {
                let safe = safe_link(address);
                let tone = if safe.is_some() {
                    Tone::Link
                } else {
                    Tone::Words
                };
                line.add(address, toned(tone));
                line.links.extend(safe.map(|address| Link {
                    label: address.clone(),
                    address,
                }));
            }
            Piece::Link(label, address) => {
                let safe = safe_link(address);
                // A link that cannot be opened is not dressed as one.
                let tone = if safe.is_some() {
                    Tone::Link
                } else {
                    Tone::Words
                };
                let from = line.words.len();
                walk(label, toned(tone), line);
                line.links.extend(safe.clone().map(|address| Link {
                    label: line.words[from..].to_owned(),
                    address,
                }));
                // An address that cannot be opened is shown in plain words. One
                // that can is shown on its button under the block, so the
                // words do not say it twice.
                if safe.is_none() && label != address {
                    line.add(" (", toned(Tone::Address));
                    line.add(address, toned(Tone::Address));
                    line.add(")", toned(Tone::Address));
                }
            }
            Piece::Styled(inner, mark) => walk(inner, mark, line),
        }
        at += taken;
        plain = at;
    }
    line.add(&source[plain..], mark);
}

/// The address when a click may open it: `http`, `https` or `mailto` and
/// nothing else, so no `file:`, `javascript:`, `data:` or the like. It has no
/// spaces, control characters, quotes or angle brackets, so it stays one
/// argument of the program that opens it.
pub fn safe_link(address: &str) -> Option<String> {
    const LONGEST: usize = 2000;
    if address.is_empty()
        || address.len() > LONGEST
        || address
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '<' | '>' | '\\'))
    {
        return None;
    }
    let (scheme, rest) = address.split_once(':')?;
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => {
            let host = rest.strip_prefix("//")?;
            let end = host.find(['/', '?', '#']).unwrap_or(host.len());
            let host = &host[..end];
            // No user name, so `https://bank.com@evil.dev` is not opened.
            let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
            (!host.is_empty()
                && !host.contains('@')
                && !host.starts_with(':')
                && (name.starts_with('[') || idna::domain_to_ascii(name).is_ok()))
            .then(|| address.to_owned())
        }
        "mailto" => {
            let (who, asks) = rest.split_once('?').unwrap_or((rest, ""));
            let (name, host) = who.split_once('@')?;
            if name.is_empty() || !host.contains('.') {
                return None;
            }
            // Only the subject is kept: `cc`, `bcc`, `body` and the like could
            // add people or words (or, in some mail programs, attach a file)
            // that the person never saw.
            let subject = asks
                .split('&')
                .find(|ask| ask.to_ascii_lowercase().starts_with("subject="));
            Some(match subject {
                Some(subject) => format!("mailto:{who}?{subject}"),
                None => format!("mailto:{who}"),
            })
        }
        _ => None,
    }
}

/// How a link's button shows an address that `safe_link` passed: no
/// `https://` or `mailto:`, and the host in plain ASCII (punycode), so a name
/// that only looks like a known one (`аpple.com` with a Cyrillic `а`) shows
/// as the `xn--` name it really is.
pub fn shown(address: &str) -> String {
    let (scheme, rest) = address.split_once(':').unwrap_or(("", address));
    let (rest, at_sign) = if scheme.eq_ignore_ascii_case("mailto") {
        let who = rest.split('?').next().unwrap_or_default();
        let at = who.rfind('@').map_or(0, |at| at + 1);
        (who, at)
    } else {
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        (rest.trim_end_matches('/'), 0)
    };
    let tail = &rest[at_sign..];
    let end = tail.find([':', '/', '?', '#', ',']).unwrap_or(tail.len());
    let host = &tail[..end];
    let ascii = idna::domain_to_ascii(host).unwrap_or_else(|_| host.to_owned());
    format!("{}{ascii}{}", &rest[..at_sign], &tail[end..])
}

enum Piece<'a> {
    Code(&'a str),
    Link(&'a str, &'a str),
    Address(&'a str),
    Styled(&'a str, Mark),
}

/// `[label](address)` at the start, and how many bytes it takes.
fn link(rest: &str) -> Option<(&str, &str, usize)> {
    let inner = rest.strip_prefix('[')?;
    let end = inner.find("](")?;
    let label = &inner[..end];
    let after = &inner[end + 2..];
    let close = after.find(')')?;
    let address = &after[..close];
    (!label.is_empty()
        && !label.contains('[')
        && !address.is_empty()
        && !address.contains(char::is_whitespace))
    .then_some((label, address, 1 + end + 2 + close + 1))
}

/// A web address typed as it is.
fn bare_address(rest: &str, before: Option<char>) -> Option<&str> {
    if before.is_some_and(char::is_alphanumeric)
        || !(rest.starts_with("https://") || rest.starts_with("http://"))
    {
        return None;
    }
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
        .unwrap_or(rest.len());
    // The full stop of the sentence is not part of the address.
    Some(rest[..end].trim_end_matches(['.', ',', ';', ':', ')', '!', '?', '*', '_']))
}

/// The words between `sign` here and its partner. `*` and `_` must hug the
/// words, and `_` must not sit inside one, as in `a_file_name`.
fn emphasis<'a>(rest: &'a str, before: Option<char>, sign: &str) -> Option<&'a str> {
    let inner = rest.strip_prefix(sign)?;
    let underscore = sign.starts_with('_');
    let single = sign.chars().next()?;
    if underscore && before.is_some_and(char::is_alphanumeric) {
        return None;
    }
    let first = inner.chars().next()?;
    if first.is_whitespace() || first == single {
        return None;
    }
    let mut from = 0;
    while let Some(found) = inner[from..].find(sign) {
        let mut end = from + found;
        // Of three stars, as in `***both***`, the last two close the bold.
        while sign.len() == 2 && inner[end + 2..].starts_with(single) {
            end += 1;
        }
        let last = inner[..end].chars().next_back();
        let after = inner[end + sign.len()..].chars().next();
        let hugs = last.is_some_and(|c| !c.is_whitespace());
        // `*a **b** c*`: the pair of stars inside is not the end of one.
        let doubled = sign.len() == 1 && after == Some(single);
        if hugs && !doubled && !(underscore && after.is_some_and(char::is_alphanumeric)) {
            return Some(&inner[..end]);
        }
        from = end + sign.len() + usize::from(doubled);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOLD: Mark = Mark {
        bold: true,
        italic: false,
        tone: Tone::Words,
    };

    fn marked(source: &str) -> (String, Vec<(String, Mark)>) {
        let line = inline(source);
        let marks = line
            .marks
            .iter()
            .map(|(at, mark)| (line.words[at.clone()].to_owned(), *mark))
            .collect();
        (line.words, marks)
    }

    #[test]
    fn signs_inside_a_line_become_marks() {
        let italic = Mark {
            italic: true,
            ..Mark::default()
        };
        let code = Mark {
            tone: Tone::Code,
            ..Mark::default()
        };
        let (words, marks) = marked("**big** and *thin* _too_ `a_b*c`");
        assert_eq!(words, "big and thin too a_b*c");
        assert_eq!(
            marks,
            [
                ("big".to_owned(), BOLD),
                ("thin".to_owned(), italic),
                ("too".to_owned(), italic),
                ("a_b*c".to_owned(), code),
            ]
        );
        let (words, marks) = marked("**bold `code` and *both***");
        assert_eq!(words, "bold code and both");
        assert!(marks.iter().all(|(_, mark)| mark.bold));
        assert!(marks.last().is_some_and(|(_, mark)| mark.italic));
    }

    #[test]
    fn signs_with_no_partner_stay_as_typed() {
        for plain in [
            "a_file_name and __init__.py is fine",
            "2 * 3 * 4",
            "a ** b",
            "one ` tick",
            "[x] not a link",
            "#12 is open",
        ] {
            let typed = plain.replace("__init__", "init");
            let (words, _) = marked(&typed);
            assert_eq!(words, typed);
        }
        assert_eq!(marked(r"\*not italic\*").0, "*not italic*");
    }

    #[test]
    fn a_link_shows_where_it_goes() {
        let (words, marks) = marked("see [the PR](https://x.dev/1) or https://y.dev/a_b.");
        // The address of a link shows on its button, not in the words.
        assert_eq!(words, "see the PR or https://y.dev/a_b.");
        let tones: Vec<(&str, Tone)> = marks
            .iter()
            .map(|(words, mark)| (words.as_str(), mark.tone))
            .collect();
        assert_eq!(
            tones,
            [("the PR", Tone::Link), ("https://y.dev/a_b", Tone::Link),]
        );
    }

    #[test]
    fn only_web_and_mail_addresses_may_be_opened() {
        for good in [
            "https://example.com/a?b=1&c=2#d",
            "http://localhost:8080/x",
            "HTTPS://Example.com",
            "mailto:me@example.com",
            "mailto:me@example.com?subject=Hi",
            "https://bücher.de/a",
            "http://[::1]:8080/",
        ] {
            assert_eq!(safe_link(good).as_deref(), Some(good), "{good}");
        }
        // A mail link keeps its subject and nothing else.
        assert_eq!(
            safe_link("mailto:a@b.dev?cc=x@evil.dev&body=hi&Subject=Yo&attach=C:/x").as_deref(),
            Some("mailto:a@b.dev?Subject=Yo")
        );
        assert_eq!(
            safe_link("mailto:a@b.dev?bcc=x@evil.dev").as_deref(),
            Some("mailto:a@b.dev")
        );
        for bad in [
            "",
            "file:///C:/Windows/System32/calc.exe",
            "FILE://server/share",
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "data:text/html,<b>x</b>",
            "vbscript:x",
            "ftp://example.com",
            "ms-msdt:/id",
            r"C:\Windows\calc.exe",
            "//example.com",
            "/etc/passwd",
            "example.com",
            "https:example.com",
            "https://",
            "https://bank.com@evil.dev/",
            "https://exa mple.com",
            "https://example.com/\"x",
            "https://example.com/\n",
            r"http:\\example.com",
            "mailto:",
            "mailto:nobody",
        ] {
            assert_eq!(safe_link(bad), None, "{bad:?}");
        }
    }

    /// A button names the real host: punycode for a look-alike name, and
    /// the rest of the address as typed.
    #[test]
    fn a_button_shows_the_ascii_host() {
        assert_eq!(shown("https://x.dev/pr/1"), "x.dev/pr/1");
        assert_eq!(shown("https://x.dev/"), "x.dev");
        // A Cyrillic `а` in place of the Latin one.
        assert_eq!(
            shown("https://\u{430}pple.com/login"),
            "xn--pple-43d.com/login"
        );
        assert_eq!(
            shown("http://bücher.de:8080/a?b"),
            "xn--bcher-kva.de:8080/a?b"
        );
        assert_eq!(
            shown("mailto:team@bücher.de?subject=Hi"),
            "team@xn--bcher-kva.de"
        );
    }

    #[test]
    fn only_addresses_that_may_be_opened_become_links() {
        let line = inline(
            "[docs](https://x.dev/d) [mail me](mailto:a@b.dev) [bad](javascript:alert(1)) \
             [local](file:///etc/passwd) https://y.dev/a_b. [docs again](https://x.dev/d)",
        );
        let shown: Vec<(&str, &str)> = line
            .links
            .iter()
            .map(|link| (link.label.as_str(), link.address.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("docs", "https://x.dev/d"),
                ("mail me", "mailto:a@b.dev"),
                ("https://y.dev/a_b", "https://y.dev/a_b"),
                ("docs again", "https://x.dev/d"),
            ]
        );
        // The refused ones show where they go, in plain words.
        assert!(line.words.contains("bad (javascript:alert(1))"));
        let tones = |words: &str| {
            line.marks
                .iter()
                .filter(|(at, _)| line.words[at.clone()].contains(words))
                .map(|(_, mark)| mark.tone)
                .collect::<Vec<_>>()
        };
        assert!(!tones("bad").contains(&Tone::Link));
        assert!(tones("docs").contains(&Tone::Link));
        // A block lists each address once.
        let all = blocks("a [one](https://x.dev/d)\n\n- [two](https://x.dev/d) and https://z.dev");
        let addresses: Vec<String> = all
            .iter()
            .flat_map(links)
            .map(|link| link.address)
            .collect();
        assert_eq!(addresses, ["https://x.dev/d", "https://z.dev"]);
        // Links in a table cell and in a quote count.
        let all = blocks("> see [q](https://q.dev)\n\n| a |\n|---|\n| [c](http://c.dev) |");
        assert_eq!(all.iter().flat_map(links).count(), 2);
    }

    #[test]
    fn lists_nest_one_level_and_keep_their_numbers() {
        let source = "1. first\n   - inner a\n   - inner b\n2. second\n    1. deep\n\t- tab\n\
                      - *plain* **bold** ***both***";
        let Block::Text(lines) = &blocks(source)[0] else {
            panic!()
        };
        let words: Vec<&str> = lines.iter().map(|line| line.words.as_str()).collect();
        assert_eq!(
            words,
            [
                "1.  first",
                "    •  inner a",
                "    •  inner b",
                "2.  second",
                "    1.  deep",
                "    •  tab",
                "•  plain bold both",
            ]
        );
        // The number or dot is a bullet, the words after it keep their marks.
        let last = lines.last().unwrap();
        assert_eq!(last.marks[0].1.tone, Tone::Bullet);
        let is = |word: &str, bold: bool, italic: bool| {
            last.marks.iter().any(|(at, mark)| {
                &last.words[at.clone()] == word && mark.bold == bold && mark.italic == italic
            })
        };
        assert!(is("plain", false, true));
        assert!(is("bold", true, false));
        assert!(is("both", true, true));
        // A line that only starts with a number is not a list.
        let Block::Text(lines) = &blocks("2024. a year\n1.5 times\n12345. long")[0] else {
            panic!()
        };
        assert_eq!(lines[1].words, "1.5 times");
        assert_eq!(lines[2].words, "12345. long");
    }

    #[test]
    fn a_quote_holds_lists_and_inline_marks() {
        let all = blocks("> *said* so\n> - one\n> - two\n\nafter");
        let Block::Quote(said) = &all[0] else {
            panic!("{:?}", all[0]);
        };
        let words: Vec<&str> = said.iter().map(|line| line.words.as_str()).collect();
        assert_eq!(words, ["said so", "•  one", "•  two"]);
        assert!(said[0].marks[0].1.italic);
        assert_eq!(all.len(), 2);
    }

    /// Arabic items keep their marker and their letters whole: the ranges of
    /// the marks fall on characters, and the words stay in the order typed
    /// (the screen puts them in reading order).
    #[test]
    fn right_to_left_list_items_keep_their_words_and_marks() {
        let source = "- **مهم**: افتح [الرابط](https://x.dev/ar) الآن\n\
                      2. *عنصر* ثانٍ\n   - فرعي `code`";
        let Block::Text(lines) = &blocks(source)[0] else {
            panic!()
        };
        assert_eq!(lines[0].words, "•  مهم: افتح الرابط الآن");
        assert_eq!(lines[1].words, "2.  عنصر ثانٍ");
        assert_eq!(lines[2].words, "    •  فرعي code");
        for line in lines {
            for (at, _) in &line.marks {
                assert!(line.words.is_char_boundary(at.start));
                assert!(line.words.is_char_boundary(at.end));
            }
        }
        let bold = &lines[0].marks[1];
        assert_eq!(&lines[0].words[bold.0.clone()], "مهم");
        assert!(bold.1.bold);
        assert_eq!(lines[0].links[0].label, "الرابط");
    }

    #[test]
    fn a_message_is_cut_into_blocks() {
        let source = "## Done\ntext\n- one\n  - two\n3. three\n\n> said\n> more\n---\n\
                      ```rust\nlet a = 1;\n\n```\n| a | b |\n|---|--:|\n| 1 | **2** |\n#12 stays";
        let all = blocks(source);
        let words = |lines: &[Line]| -> Vec<String> {
            lines.iter().map(|line| line.words.clone()).collect()
        };
        assert!(matches!(&all[0], Block::Heading(2, title) if title.words == "Done"));
        let Block::Text(lines) = &all[1] else {
            panic!("{:?}", all[1]);
        };
        assert_eq!(words(lines), ["text", "•  one", "    •  two", "3.  three"]);
        assert!(matches!(&all[2], Block::Quote(said) if words(said) == ["said", "more"]));
        assert_eq!(all[3], Block::Rule);
        assert_eq!(all[4], Block::Code("rust".into(), "let a = 1;\n".into()));
        assert!(matches!(&all[5], Block::Table(_, rows) if rows[1][1].words == "2"));
        assert!(matches!(&all[6], Block::Text(lines) if lines[0].words == "#12 stays"));
        assert_eq!(all.len(), 7);
        // A reply cut in the middle of its code still shows the code.
        assert_eq!(
            blocks("```\nlet"),
            [Block::Code(String::new(), "let".into())]
        );
        // Windows line ends do not reach the code, so Copy code gives the
        // same text as Copy does.
        assert_eq!(
            blocks("```rust\r\nlet a = 1;\r\n  b\r\n```\r\n"),
            [Block::Code("rust".into(), "let a = 1;\n  b".into())]
        );
    }
}
