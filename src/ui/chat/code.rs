//! The code blocks of a message (issues #17 and #35): which language the
//! fence names, and the colour of each word of the code.
//!
//! Words are coloured with the grammars that come with `syntect` (the ones
//! Sublime Text uses), read by its pure-Rust regex engine, so nothing is
//! compiled from C. Its grammars have no TOML, so TOML has a small reader of
//! its own; TypeScript is read as JavaScript.
//!
//! A block is coloured once, when its message is first shown, and kept: a
//! frame only reads the kept colours. A reply that is still coming in grows
//! line by line, so the lines already read are not read again.

use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroUsize;
use std::ops::Range;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use lru::LruCache;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};

use super::markdown::{Mark, Tone};
use super::text::Marks;

/// What a word of code is, for its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Syntax {
    Comment,
    Keyword,
    /// A string.
    Quoted,
    /// A number, `true` or `null`.
    Number,
    Function,
    Type,
    /// The key of a JSON, YAML or TOML entry, or a shell variable.
    Key,
    /// A line a diff adds.
    Added,
    /// A line a diff removes.
    Removed,
    /// A diff's file names and `@@` lines, or a Rust attribute.
    Meta,
}

/// Which reader colours a language.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Grammar {
    /// A grammar of `syntect`, by a name or file extension it knows.
    Bundled(String),
    Toml,
}

/// The language a code block's fence names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Language {
    /// What the block's header shows.
    pub label: String,
    /// None: the code is shown in one colour.
    grammar: Option<Grammar>,
}

#[cfg(test)]
impl Language {
    pub fn coloured(&self) -> bool {
        self.grammar.is_some()
    }
}

/// The languages most code in a chat is in: the name the header shows, the
/// names a fence gives them, and their grammar.
const KNOWN: &[(&str, &[&str], &str)] = &[
    ("Rust", &["rust", "rs"], "rs"),
    (
        "TypeScript",
        &["typescript", "ts", "tsx", "mts", "cts"],
        "js",
    ),
    (
        "JavaScript",
        &["javascript", "js", "jsx", "mjs", "cjs", "node"],
        "js",
    ),
    ("Python", &["python", "py", "python3", "py3"], "py"),
    (
        "Shell",
        &["shell", "sh", "bash", "zsh", "console", "shellsession"],
        "sh",
    ),
    ("JSON", &["json", "jsonc", "json5"], "json"),
    ("YAML", &["yaml", "yml"], "yaml"),
    ("TOML", &["toml"], ""),
    ("Diff", &["diff", "patch"], "diff"),
    ("Go", &["go", "golang"], "go"),
    (
        "SQL",
        &["sql", "postgres", "postgresql", "mysql", "sqlite"],
        "sql",
    ),
];

/// The language of a fence's info string: ```` ```rust ````, ```` ```ts title="a.ts" ````,
/// ```` ```rust,ignore ````. A name not known here is still shown, and its
/// code is coloured if a bundled grammar knows it.
pub fn language(info: &str) -> Language {
    let word = info
        .trim()
        .trim_start_matches(['{', '.'])
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | '}'))
        .next()
        .unwrap_or_default();
    if word.is_empty() {
        return Language {
            label: "Code".to_owned(),
            grammar: None,
        };
    }
    let lower = word.to_ascii_lowercase();
    if let Some((label, _, token)) = KNOWN.iter().find(|(_, names, _)| names.contains(&&*lower)) {
        let grammar = if token.is_empty() {
            Grammar::Toml
        } else {
            Grammar::Bundled((*token).to_owned())
        };
        return Language {
            label: (*label).to_owned(),
            grammar: Some(grammar),
        };
    }
    let known = SYNTAXES
        .find_syntax_by_token(&lower)
        .is_some_and(|syntax| syntax.name != "Plain Text");
    Language {
        label: word.to_owned(),
        grammar: known.then_some(Grammar::Bundled(lower)),
    }
}

/// The bundled grammars, read from the app the first time code is coloured
/// (or ahead of time by `warm`).
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);

/// Gets the grammars ready on a thread of their own, so that the first code
/// block does not wait for them. A grammar builds its patterns the first time
/// it reads (about 30 ms for Rust), so each reads a line here.
pub fn warm() {
    // Not joined: quitting while it runs just ends it with the process.
    let spawned = std::thread::Builder::new()
        .name("code-warm".to_owned())
        .spawn(|| {
            let mut colours = Colours::default();
            for (_, names, _) in KNOWN {
                colours.of(&language(names[0]), "a = \"b\" # c\nd(1)");
            }
        });
    // No thread: the grammars load when the first code block is shown.
    drop(spawned);
}

/// Longer code is shown in one colour: reading it would hold up the window.
const MOST_BYTES: usize = 256 * 1024;
/// So is code with a longer line, as minified JSON has.
const LONGEST_LINE: usize = 4000;
/// How many coloured blocks are kept for blocks shown again.
const KEPT: usize = 256;
/// How many replies coming in at once can grow without being read again.
const GROWING: usize = 4;
/// The most time one block may hold up the window. Past it the block is
/// plain, and reading goes on from there if the block grows.
const BUDGET: Duration = Duration::from_millis(100);
/// How many lines are read between looks at the clock.
const CHECK_EVERY: usize = 64;

/// The colours of code, kept between frames and between messages.
pub struct Colours {
    /// The colours of a block, by its language and code. None: plain.
    done: LruCache<u64, Option<Marks>>,
    /// Where reading stopped in blocks that may still grow.
    growing: VecDeque<Growing>,
    budget: Duration,
    /// How many blocks were read, for tests.
    #[cfg(test)]
    pub reads: usize,
}

impl Default for Colours {
    fn default() -> Self {
        Self {
            done: LruCache::new(NonZeroUsize::new(KEPT).expect("not zero")),
            growing: VecDeque::new(),
            budget: BUDGET,
            #[cfg(test)]
            reads: 0,
        }
    }
}

/// A block read up to the end of its last whole line.
struct Growing {
    /// The kept colours of the block it was read for. A longer block takes
    /// their place, so a reply that grows does not fill the cache.
    of: u64,
    grammar: Grammar,
    /// The bytes read, and their hash.
    read: usize,
    hash: u64,
    reader: Reader,
    lines: Vec<Vec<(Range<usize>, Mark)>>,
}

impl Growing {
    fn starts(&self, grammar: &Grammar, code: &str) -> bool {
        self.grammar == *grammar
            && code.len() > self.read
            && code.as_bytes()[self.read - 1] == b'\n'
            && hash(&code[..self.read]) == self.hash
    }
}

fn hash(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

impl Colours {
    /// The colours of each line of `code`, or None to show it plain.
    pub fn of(&mut self, language: &Language, code: &str) -> Option<Marks> {
        let grammar = language.grammar.as_ref()?;
        let key = hash((grammar, code));
        if let Some(kept) = self.done.get(&key) {
            return kept.clone();
        }
        #[cfg(test)]
        {
            self.reads += 1;
        }
        let marks = self.read(grammar, code, key).map(Arc::new);
        self.done.put(key, marks.clone());
        marks
    }

    fn read(
        &mut self,
        grammar: &Grammar,
        code: &str,
        key: u64,
    ) -> Option<Vec<Vec<(Range<usize>, Mark)>>> {
        if code.len() > MOST_BYTES {
            return None;
        }
        let lines: Vec<&str> = code.split('\n').collect();
        if lines.iter().any(|line| line.len() > LONGEST_LINE) {
            return None;
        }
        let (mut reader, mut done) = match self
            .growing
            .iter()
            .filter(|growing| growing.starts(grammar, code))
            .max_by_key(|growing| growing.read)
        {
            Some(growing) => {
                let shorter = growing.of;
                let found = (growing.reader.clone(), growing.lines.clone());
                self.done.pop(&shorter);
                found
            }
            None => (Reader::new(grammar)?, Vec::new()),
        };
        let last = lines.len() - 1;
        let started = Instant::now();
        // Where the line being read starts.
        let mut at_byte: usize = lines[..done.len()].iter().map(|line| line.len() + 1).sum();
        for (at, line) in lines.iter().enumerate().skip(done.len()) {
            // The last line may not be whole yet: remember where it starts.
            // A block that takes too long is left plain, and remembered the
            // same way, so that the next read of it goes on from here.
            let late = at % CHECK_EVERY == 0 && started.elapsed() > self.budget;
            if at > 0 && (at == last || late) {
                let kept = Growing {
                    of: key,
                    grammar: grammar.clone(),
                    read: at_byte,
                    hash: hash(&code[..at_byte]),
                    reader: reader.clone(),
                    lines: done.clone(),
                };
                self.growing
                    .retain(|growing| growing.read != kept.read || growing.hash != kept.hash);
                self.growing.push_front(kept);
                self.growing.truncate(GROWING);
                if late && at != last {
                    return None;
                }
            }
            done.push(reader.line(line)?);
            at_byte += line.len() + 1;
        }
        Some(done)
    }
}

/// Reads code line by line, and carries what one line leaves open (a
/// comment, a string) to the next.
#[derive(Clone)]
enum Reader {
    Bundled(ParseState, ScopeStack),
    /// The quotes of a TOML string that is still open.
    Toml(Option<&'static str>),
}

impl Reader {
    fn new(grammar: &Grammar) -> Option<Self> {
        Some(match grammar {
            Grammar::Bundled(token) => {
                let syntax = SYNTAXES.find_syntax_by_token(token)?;
                Self::Bundled(ParseState::new(syntax), ScopeStack::new())
            }
            Grammar::Toml => Self::Toml(None),
        })
    }

    /// The marked parts of one line. None if the grammar fails on it.
    fn line(&mut self, line: &str) -> Option<Vec<(Range<usize>, Mark)>> {
        let mut parts: Vec<(Range<usize>, Syntax)> = Vec::new();
        let mut add = |at: Range<usize>, syntax: Option<Syntax>| {
            let at = at.start.min(line.len())..at.end.min(line.len());
            let Some(syntax) = syntax.filter(|_| !at.is_empty()) else {
                return;
            };
            match parts.last_mut() {
                Some((last, was)) if *was == syntax && last.end == at.start => last.end = at.end,
                _ => parts.push((at, syntax)),
            }
        };
        match self {
            Self::Bundled(state, stack) => {
                // The grammars expect each line to end with its newline.
                let ops = state.parse_line(&format!("{line}\n"), &SYNTAXES).ok()?;
                let mut from = 0;
                for (at, op) in ops {
                    add(from..at, syntax_of(stack.as_slice()));
                    stack.apply(&op).ok()?;
                    from = at;
                }
                add(from..line.len(), syntax_of(stack.as_slice()));
            }
            Self::Toml(open) => toml(line, open, &mut add),
        }
        let marks = parts.into_iter().map(|(at, syntax)| {
            let mark = Mark {
                tone: Tone::Syntax(syntax),
                ..Mark::default()
            };
            (at, mark)
        });
        Some(marks.collect())
    }
}

/// What a grammar's scope means for the colour of its words.
#[derive(Clone, Copy)]
enum Rule {
    Paint(Syntax),
    /// The plain colour, whatever holds it.
    Plain,
    /// What holds it decides.
    Outward,
}

/// The first rule whose scope starts the word's scope decides, from the
/// innermost scope out. Scope names follow Sublime Text's.
static RULES: LazyLock<Vec<(Scope, Rule)>> = LazyLock::new(|| {
    use Rule::{Outward, Paint, Plain};
    use Syntax::*;
    [
        ("comment", Paint(Comment)),
        ("string", Paint(Quoted)),
        ("constant", Paint(Number)),
        ("markup.inserted", Paint(Added)),
        ("markup.deleted", Paint(Removed)),
        ("markup.changed", Paint(Meta)),
        ("meta.diff", Paint(Meta)),
        ("keyword.operator.word", Paint(Keyword)),
        ("keyword.operator", Plain),
        ("keyword", Paint(Keyword)),
        ("storage", Paint(Keyword)),
        ("variable.language", Paint(Keyword)),
        ("entity.name.function", Paint(Function)),
        ("support.function", Paint(Function)),
        ("variable.function", Paint(Function)),
        ("entity.name.tag", Paint(Key)),
        ("entity.other.attribute-name", Paint(Key)),
        ("support.type.property-name", Paint(Key)),
        ("variable.other.readwrite.shell", Paint(Key)),
        ("entity.name", Paint(Type)),
        ("entity.other.inherited-class", Paint(Type)),
        ("support.type", Paint(Type)),
        ("support.class", Paint(Type)),
        ("support.constant", Paint(Number)),
        ("meta.annotation", Paint(Meta)),
        ("punctuation", Outward),
    ]
    .into_iter()
    .filter_map(|(name, rule)| Some((Scope::new(name).ok()?, rule)))
    .collect()
});

/// The keys of JSON objects, which are strings too.
static KEYS: LazyLock<Vec<Scope>> = LazyLock::new(|| {
    ["meta.mapping.key", "meta.structure.dictionary.key"]
        .into_iter()
        .filter_map(|name| Scope::new(name).ok())
        .collect()
});

fn syntax_of(stack: &[Scope]) -> Option<Syntax> {
    let held = |prefixes: &[Scope]| {
        stack
            .iter()
            .any(|scope| prefixes.iter().any(|prefix| prefix.is_prefix_of(*scope)))
    };
    if held(&KEYS) {
        return Some(Syntax::Key);
    }
    for scope in stack.iter().rev() {
        let rule = RULES
            .iter()
            .find(|(prefix, _)| prefix.is_prefix_of(*scope))
            .map(|(_, rule)| *rule);
        match rule {
            Some(Rule::Paint(syntax)) => return Some(syntax),
            Some(Rule::Plain) => return None,
            Some(Rule::Outward) | None => {}
        }
    }
    None
}

/// One line of TOML: `[tables]`, `keys =`, strings, numbers, dates and
/// `true`, and `# comments`. `open` is a `"""` or `'''` string that goes on
/// past the end of a line.
fn toml(
    line: &str,
    open: &mut Option<&'static str>,
    add: &mut impl FnMut(Range<usize>, Option<Syntax>),
) {
    let bytes = line.as_bytes();
    let mut at = 0;
    if let Some(quotes) = *open {
        let end = closing(line, 0, quotes);
        add(0..end.unwrap_or(line.len()), Some(Syntax::Quoted));
        match end {
            Some(end) => {
                *open = None;
                at = end;
            }
            None => return,
        }
    }
    let start = line.len() - line.trim_start().len();
    if at == 0 && line[start..].starts_with('[') {
        let end = line[start..]
            .find(']')
            .map_or(line.len(), |end| start + end + 1);
        let end = line[end..].strip_prefix(']').map_or(end, |_| end + 1);
        add(start..end, Some(Syntax::Type));
        at = end;
    }
    // A key: everything before the first `=`, outside quotes.
    let mut key = at == 0;
    while at < bytes.len() {
        let c = bytes[at];
        if c == b'#' {
            add(at..line.len(), Some(Syntax::Comment));
            return;
        }
        if c == b'"' || c == b'\'' {
            let quotes: &'static str = match (
                line[at..].starts_with("\"\"\""),
                line[at..].starts_with("'''"),
            ) {
                (true, _) => "\"\"\"",
                (_, true) => "'''",
                _ if c == b'"' => "\"",
                _ => "'",
            };
            let end = closing(line, at + quotes.len(), quotes);
            let syntax = if key { Syntax::Key } else { Syntax::Quoted };
            add(at..end.unwrap_or(line.len()), Some(syntax));
            match end {
                Some(end) => at = end,
                None => {
                    if quotes.len() == 3 {
                        *open = Some(quotes);
                    }
                    return;
                }
            }
            continue;
        }
        if c == b'=' {
            key = false;
            at += 1;
            continue;
        }
        if c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'+' | b'.' | b':') {
            let end = line[at..]
                .find(|c: char| {
                    !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.' | ':'))
                })
                .map_or(line.len(), |end| at + end);
            let word = &line[at..end];
            let syntax = if key {
                Some(Syntax::Key)
            } else if word == "true"
                || word == "false"
                || word.starts_with(|c: char| c.is_ascii_digit() || c == '+' || c == '-')
            {
                Some(Syntax::Number)
            } else {
                None
            };
            add(at..end, syntax);
            at = end;
            continue;
        }
        at += line[at..].chars().next().map_or(1, char::len_utf8);
    }
}

/// Where a string that started before `from` ends: just past its closing
/// quotes, which a backslash does not escape in a `'` string.
fn closing(line: &str, from: usize, quotes: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut at = from;
    while at < bytes.len() {
        if bytes[at] == b'\\' && quotes.starts_with('"') {
            at += 2;
            continue;
        }
        if bytes[at..].starts_with(quotes.as_bytes()) {
            return Some(at + quotes.len());
        }
        at += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words of each line of `code` that have a colour, with it.
    fn painted(info: &str, code: &str) -> Vec<(String, Syntax)> {
        let mut colours = Colours::default();
        let marks = colours.of(&language(info), code).expect("coloured");
        let lines: Vec<&str> = code.split('\n').collect();
        marks
            .iter()
            .zip(lines)
            .flat_map(|(marks, line)| {
                marks.iter().map(move |(at, mark)| {
                    let Tone::Syntax(syntax) = mark.tone else {
                        panic!("{mark:?}");
                    };
                    (line[at.clone()].to_owned(), syntax)
                })
            })
            .collect()
    }

    fn has(painted: &[(String, Syntax)], words: &str, syntax: Syntax) -> bool {
        painted
            .iter()
            .any(|(said, was)| said.trim() == words && *was == syntax)
    }

    #[test]
    fn the_fence_names_the_language() {
        for (info, label, coloured) in [
            ("rust", "Rust", true),
            ("  Rust  ", "Rust", true),
            ("rs", "Rust", true),
            ("rust,ignore", "Rust", true),
            ("ts title=\"cart.ts\"", "TypeScript", true),
            ("tsx", "TypeScript", true),
            ("{.python}", "Python", true),
            ("bash", "Shell", true),
            ("console", "Shell", true),
            ("json", "JSON", true),
            ("yml", "YAML", true),
            ("toml", "TOML", true),
            ("patch", "Diff", true),
            ("golang", "Go", true),
            ("sql", "SQL", true),
            // Bundled, but not in the list: shown as typed, still coloured.
            ("java", "java", true),
            ("", "Code", false),
            ("brainfuck", "brainfuck", false),
            ("made-up", "made-up", false),
        ] {
            let language = language(info);
            assert_eq!(language.label, label, "{info:?}");
            assert_eq!(language.coloured(), coloured, "{info:?}");
        }
    }

    #[test]
    fn every_listed_language_is_coloured() {
        let samples = [
            ("rust", "// note\nfn main() { let a = \"hi\"; }", "fn"),
            ("ts", "const a: number = 1; // x", "const"),
            ("js", "function go() { return 'x'; }", "function"),
            ("py", "def go():\n    return 'x'  # y", "def"),
            ("sh", "export A=1\necho \"$HOME\" # x", "echo"),
            ("json", "{\"name\": \"x\", \"n\": 2}", "\"name\""),
            ("yaml", "name: x\nn: 2 # y", "name"),
            ("toml", "[package]\nname = \"x\" # y", "[package]"),
            ("diff", "--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new", "+new"),
            ("go", "func main() { fmt.Println(\"x\") }", "func"),
            ("sql", "SELECT id FROM users; -- x", "SELECT"),
        ];
        for (info, code, word) in samples {
            let painted = painted(info, code);
            assert!(
                painted.iter().any(|(said, _)| said.trim() == word),
                "{info}: {word} in {painted:?}"
            );
            assert!(
                painted.iter().any(|(_, syntax)| *syntax == Syntax::Comment
                    || *syntax == Syntax::Quoted
                    || *syntax == Syntax::Added),
                "{info}: {painted:?}"
            );
        }
    }

    #[test]
    fn words_get_the_colour_of_what_they_are() {
        let rust = painted(
            "rust",
            "// note\npub fn main() -> u32 { let a = \"hi\"; 42 }",
        );
        assert!(has(&rust, "// note", Syntax::Comment), "{rust:?}");
        assert!(has(&rust, "fn", Syntax::Keyword), "{rust:?}");
        assert!(has(&rust, "main", Syntax::Function), "{rust:?}");
        assert!(has(&rust, "\"hi\"", Syntax::Quoted), "{rust:?}");
        assert!(has(&rust, "42", Syntax::Number), "{rust:?}");
        let json = painted("json", "{\"name\": \"x\", \"on\": true}");
        assert!(has(&json, "\"name\"", Syntax::Key), "{json:?}");
        assert!(has(&json, "\"x\"", Syntax::Quoted), "{json:?}");
        assert!(has(&json, "true", Syntax::Number), "{json:?}");
        let diff = painted("diff", "@@ -1 +1 @@\n-old\n+new");
        assert!(has(&diff, "-old", Syntax::Removed), "{diff:?}");
        assert!(has(&diff, "+new", Syntax::Added), "{diff:?}");
        let toml = painted(
            "toml",
            "[dependencies]\nserde = { version = \"1\", default = false } # why\nnote = \"\"\"\nmore\n\"\"\"",
        );
        assert!(has(&toml, "[dependencies]", Syntax::Type), "{toml:?}");
        assert!(has(&toml, "serde", Syntax::Key), "{toml:?}");
        assert!(has(&toml, "\"1\"", Syntax::Quoted), "{toml:?}");
        assert!(has(&toml, "false", Syntax::Number), "{toml:?}");
        assert!(has(&toml, "# why", Syntax::Comment), "{toml:?}");
        assert!(has(&toml, "more", Syntax::Quoted), "{toml:?}");
    }

    #[test]
    fn unknown_languages_are_plain() {
        let mut colours = Colours::default();
        assert!(colours.of(&language("brainfuck"), "+++[>+<-]").is_none());
        assert!(colours.of(&language(""), "let a = 1;").is_none());
        // Too long to read without holding up the window.
        let minified = format!("{{\"a\": \"{}\"}}", "x".repeat(LONGEST_LINE));
        assert!(colours.of(&language("json"), &minified).is_none());
    }

    /// A block is read once, however often it is shown; a reply that grows
    /// is read on from where it was.
    #[test]
    fn colours_are_read_once_and_kept() {
        let mut colours = Colours::default();
        let rust = language("rust");
        let code = "fn a() {}\nfn b() {}";
        let first = colours.of(&rust, code).expect("coloured");
        let again = colours.of(&rust, code).expect("coloured");
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(colours.reads, 1);
        // Another language is another block.
        assert!(colours.of(&language("js"), code).is_some());
        assert_eq!(colours.reads, 2);
        // Growing: the same colours as when read from the start.
        let longer = "fn a() {}\nfn b() {}\n/* one\ntwo */ fn c() {}";
        colours
            .of(&rust, "fn a() {}\nfn b() {}\n/* one\nt")
            .expect("coloured");
        let grown = colours.of(&rust, longer).expect("coloured");
        let fresh = Colours::default().of(&rust, longer).expect("coloured");
        assert_eq!(*grown, *fresh);
        assert!(colours.growing.iter().any(|growing| growing.read > 0));
    }

    /// Editing an earlier line of a block that was read is read from the
    /// start, not from the saved place.
    #[test]
    fn an_edited_line_is_read_again() {
        let mut colours = Colours::default();
        let rust = language("rust");
        colours
            .of(&rust, "/* a\nb */ fn c() {}\nlet d = 1;\nlet e")
            .expect("coloured");
        // The comment no longer opens, so line 2 changes too.
        let edited = "// a\nb */ fn c() {}\nlet d = 1;\nlet e = 2;";
        let kept = colours.of(&rust, edited).expect("coloured");
        let fresh = Colours::default().of(&rust, edited).expect("coloured");
        assert_eq!(*kept, *fresh);
    }

    /// A block that takes too long is plain, and a block that grows from it
    /// goes on from where it stopped to the same colours.
    #[test]
    fn a_slow_block_is_plain_and_resumes() {
        let rust = language("rust");
        let line = "let a = \"x\"; // note\n";
        let short = line.repeat(CHECK_EVERY * 2);
        let long = format!("{short}{}", line.repeat(CHECK_EVERY));
        let mut colours = Colours::default();
        colours.budget = Duration::ZERO;
        assert!(colours.of(&rust, &short).is_none());
        // Plain is kept for the same code.
        assert!(colours.of(&rust, &short).is_none());
        assert_eq!(colours.reads, 1);
        colours.budget = Duration::from_secs(60);
        let grown = colours.of(&rust, &long).expect("coloured");
        let fresh = Colours::default().of(&rust, &long).expect("coloured");
        assert_eq!(*grown, *fresh);
    }

    /// Big and odd code comes back quickly, coloured or not, and never
    /// panics: 10 000 lines, a line of quotes and escapes, deep nesting.
    #[test]
    fn pathological_code_does_not_hold_up_the_window() {
        let long_line = "\"\\'`/*".repeat(LONGEST_LINE / 6);
        let nested = format!("{}{}", "(".repeat(3000), "[".repeat(900));
        let many = "x = (a + b) * \"s\"\n".repeat(10_000);
        let start = Instant::now();
        for info in [
            "rust", "js", "py", "sh", "json", "yaml", "toml", "sql", "diff",
        ] {
            for code in [&long_line, &nested, &many] {
                let mut colours = Colours::default();
                colours.of(&language(info), code);
            }
        }
        // Debug builds are slow, so this only catches a stall without end.
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "{:?}",
            start.elapsed()
        );
    }

    /// Not a check: how long the first block takes. Run with
    /// `cargo test first_colours_take -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn first_colours_take() {
        let start = std::time::Instant::now();
        LazyLock::force(&SYNTAXES);
        let loaded = start.elapsed();
        let code = include_str!("markdown.rs");
        let start = std::time::Instant::now();
        let mut colours = Colours::default();
        colours
            .of(&language("rust"), "fn main() {}")
            .expect("coloured");
        let first = start.elapsed();
        let start = std::time::Instant::now();
        colours.of(&language("rust"), code).expect("coloured");
        let whole = start.elapsed();
        let start = std::time::Instant::now();
        for (info, code) in [("json", "{\"a\": 1}"), ("sh", "echo hi"), ("py", "x = 1")] {
            colours.of(&language(info), code).expect("coloured");
        }
        let others = start.elapsed();
        println!(
            "grammars {loaded:?}, first Rust block {first:?}, {} lines of Rust {whole:?}, first JSON+shell+Python {others:?}",
            code.lines().count()
        );
    }
}
