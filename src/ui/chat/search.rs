//! Search inside the open chat (#36). Ctrl+F opens a slim bar over the chat;
//! Enter and Shift+Enter (or Down and Up) go through the matches, and Esc
//! closes it.
//!
//! The words are read into an index when the bar opens, and again only when
//! the chat changes (a new message, another thread). Each message's words are
//! kept by their key, so a new message reads only its own. Typing scans the
//! index; drawing only looks up what was found. Nothing is searched per frame.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use iced::widget::{Row as Line, container, text, text_input};
use iced::{Center, Fill};

use super::Event;
use super::text::Spots;
#[cfg(test)]
use super::text::Texts;
use super::window::Key;
use crate::focus::button;
use crate::icons::{Icon, icon};
use crate::model::Thread;
use crate::style::{FOUND_HERE, MUTED, TEXT_2, ghost, icon_size, input, sp, text_size};
use crate::ui::{El, nav, tip};
use crate::{Message, words};

/// The search box, to put the keyboard in it.
pub const INPUT: &str = "chat-search";

/// What the user does with the search bar.
#[derive(Clone, Debug)]
pub enum Find {
    /// Ctrl+F: open the bar, or put the keyboard back in it.
    Open,
    Query(String),
    /// To the newer match (Enter, Down) or the older one (Shift+Enter, Up).
    Next,
    Prev,
    /// Search every thread of the chat, not only the open one.
    Everywhere(bool),
    Close,
}

/// A message search looks in, as the chat lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub key: Key,
    pub thread: Thread,
    /// The `steps_open` key of the finished turn that folds it away.
    pub fold: Option<usize>,
    /// The `steps_open` key that shows all of a long message.
    pub more: usize,
    /// The text key of its words, and of its first lines when it is long
    /// and shown cut.
    pub full: u64,
    pub cut: Option<u64>,
}

/// One line of a message's words, as search compares them.
struct Words {
    part: usize,
    editor: usize,
    line: usize,
    folded: String,
    /// Where each byte of `folded` came from in the line; none when every
    /// byte is where it was.
    map: Option<Vec<usize>>,
}

/// A match in one message's words: block, editor, line and bytes.
type Spot = (usize, usize, usize, Range<usize>);

#[derive(Default)]
pub struct Search {
    pub open: bool,
    pub query: String,
    pub everywhere: bool,
    /// What the index was built for. It is built again when this changes.
    built: Option<u64>,
    places: Vec<Place>,
    /// The words of each message, by text key, read once.
    words: HashMap<u64, Vec<Words>>,
    /// The matches in the order the chat lists them: the place, and which
    /// match it is in that place's words.
    hits: Vec<(usize, usize)>,
    /// The matches in each message's words, by text key.
    spots: HashMap<u64, Vec<Spot>>,
    /// The match the search is on.
    at: Option<usize>,
}

#[cfg(test)]
thread_local! {
    /// How often the index was built: never on drawing.
    pub static BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Search {
    /// Whether the index was made for this state of the chat.
    pub fn fresh(&self, stamp: u64) -> bool {
        self.built == Some(stamp)
    }

    /// Whether the words with this text key were read.
    pub fn knows(&self, key: u64) -> bool {
        self.words.contains_key(&key)
    }

    /// Reads the words of these places: those read before are kept, `read`
    /// has the lines of the others (see `text::lines`). The match the search
    /// was on stays, when it is still there.
    pub fn index(&mut self, stamp: u64, places: Vec<Place>, mut read: Lines) {
        #[cfg(test)]
        BUILT.with(|n| n.set(n.get() + 1));
        let was = self.hit().map(|(place, nth)| (self.places[place].key, nth));
        let mut old = std::mem::take(&mut self.words);
        for key in places
            .iter()
            .flat_map(|place| [Some(place.full), place.cut])
        {
            let Some(key) = key else { continue };
            if self.words.contains_key(&key) {
                continue;
            }
            if let Some(words) = old.remove(&key).or_else(|| read.remove(&key).map(words)) {
                self.words.insert(key, words);
            }
        }
        self.places = places;
        self.built = Some(stamp);
        self.find();
        let again = was.and_then(|(key, nth)| {
            let place = self.places.iter().position(|place| place.key == key)?;
            self.hits.iter().position(|&hit| hit == (place, nth))
        });
        self.at = again.or(self.hits.len().checked_sub(1));
    }

    /// New words to look for: the search goes to the newest match.
    pub fn look_for(&mut self, query: String) {
        self.query = query;
        self.find();
        self.at = self.hits.len().checked_sub(1);
    }

    /// Finds the words in the index.
    fn find(&mut self) {
        self.hits.clear();
        self.spots.clear();
        let (needle, _) = fold(self.query.trim());
        if needle.is_empty() {
            return;
        }
        for (&key, lines) in &self.words {
            let found: Vec<Spot> = lines
                .iter()
                .flat_map(|words| {
                    spans(&words.folded, words.map.as_deref(), &needle)
                        .into_iter()
                        .map(|range| (words.part, words.editor, words.line, range))
                })
                .collect();
            if !found.is_empty() {
                self.spots.insert(key, found);
            }
        }
        for (at, place) in self.places.iter().enumerate() {
            let count = self.spots.get(&place.full).map_or(0, Vec::len);
            self.hits.extend((0..count).map(|nth| (at, nth)));
        }
    }

    /// Goes `by` matches on, round from the newest to the oldest.
    pub fn step(&mut self, by: isize) {
        let total = self.hits.len() as isize;
        if total == 0 {
            return;
        }
        let from = self
            .at
            .map_or(if by > 0 { -1 } else { total }, |at| at as isize);
        self.at = Some((from + by).rem_euclid(total) as usize);
    }

    /// The place and the match in its words the search is on.
    fn hit(&self) -> Option<(usize, usize)> {
        self.hits.get(self.at?).copied()
    }

    /// The match the search is on, as (1-based) number, and how many there are.
    pub fn count(&self) -> (Option<usize>, usize) {
        (self.at.map(|at| at + 1), self.hits.len())
    }

    /// The message the search is on, and whether its match is past the first
    /// lines that a long message shows.
    pub fn target(&self) -> Option<(&Place, bool)> {
        let (at, nth) = self.hit()?;
        let place = &self.places[at];
        let hidden = place
            .cut
            .is_some_and(|cut| nth >= self.spots.get(&cut).map_or(0, Vec::len));
        Some((place, hidden))
    }

    /// The item in the chat the search is on.
    pub fn current(&self) -> Option<Key> {
        if !self.open {
            return None;
        }
        self.target().map(|(place, _)| place.key)
    }

    /// The words to mark in the chat, by message, block and editor.
    pub fn marks(&self) -> HashMap<(u64, usize, usize), Spots> {
        let here = self.hit().map(|(at, nth)| (&self.places[at], nth));
        let mut all: HashMap<(u64, usize, usize), Vec<(usize, Range<usize>, bool)>> =
            HashMap::new();
        for (&key, spots) in &self.spots {
            for (nth, (part, editor, line, range)) in spots.iter().enumerate() {
                // A long message shown cut has the same matches first.
                let current = here.is_some_and(|(place, at)| {
                    at == nth && (place.full == key || place.cut == Some(key))
                });
                let line = (*line, range.clone(), current);
                all.entry((key, *part, *editor)).or_default().push(line);
            }
        }
        all.into_iter()
            .map(|(at, spots)| (at, Arc::new(spots)))
            .collect()
    }

    /// Forgets the index; the words and the choice of threads stay for the
    /// next time the bar opens.
    pub fn close(&mut self) {
        let (query, everywhere) = (std::mem::take(&mut self.query), self.everywhere);
        *self = Self {
            query,
            everywhere,
            ..Self::default()
        };
    }
}

/// The lines of messages' words by text key: (block, editor, line, words).
pub type Lines = HashMap<u64, Vec<(usize, usize, usize, String)>>;

fn words(lines: Vec<(usize, usize, usize, String)>) -> Vec<Words> {
    let words = lines.into_iter().map(|(part, editor, line, words)| {
        let (folded, map) = fold(&words);
        Words {
            part,
            editor,
            line,
            folded,
            map,
        }
    });
    words.collect()
}

/// Arabic short vowels and other marks over or under a letter, and the
/// tatweel that stretches a word: a search for the bare word finds them.
fn is_mark(c: char) -> bool {
    matches!(c, '\u{064B}'..='\u{065F}' | '\u{0670}' | '\u{0640}')
}

/// Words as search compares them: in lower case, without Arabic vowel marks,
/// with every form of alef as the bare one. Also where each byte of the
/// result came from, when that is not the same place.
pub fn fold(words: &str) -> (String, Option<Vec<usize>>) {
    let mut folded = String::with_capacity(words.len());
    let mut map = Vec::with_capacity(words.len() + 1);
    let mut same = true;
    for (at, c) in words.char_indices() {
        if is_mark(c) {
            same = false;
            continue;
        }
        let before = folded.len();
        match c {
            'أ' | 'إ' | 'آ' | 'ٱ' => folded.push('ا'),
            c => folded.extend(c.to_lowercase()),
        }
        let grew = folded.len() - before;
        same &= grew == c.len_utf8();
        map.extend(std::iter::repeat_n(at, grew));
    }
    map.push(words.len());
    (folded, (!same).then_some(map))
}

/// Where `needle` is in folded words, as bytes of the words they were folded
/// from. The marks after a found letter go with it.
fn spans(folded: &str, map: Option<&[usize]>, needle: &str) -> Vec<Range<usize>> {
    folded
        .match_indices(needle)
        .map(|(start, found)| {
            let end = start + found.len();
            match map {
                Some(map) => {
                    let from = map[start];
                    // A needle that ends inside a letter that grew in lower
                    // case still marks that whole letter.
                    let to = map[end..]
                        .iter()
                        .copied()
                        .find(|&to| to > from)
                        .unwrap_or(from);
                    from..to
                }
                None => start..end,
            }
        })
        .collect()
}

/// While the bar is open, Enter and Shift+Enter, Down and Up go through the
/// matches. Only keys no box took: the chat box keeps its own.
pub fn keys() -> iced::Subscription<Message> {
    iced::event::listen_with(|event, status, _| key(&event, status))
}

fn key(event: &iced::Event, status: iced::event::Status) -> Option<Message> {
    use iced::keyboard::{Event as Keyboard, Key, Modifiers, key::Named};
    let iced::Event::Keyboard(Keyboard::KeyPressed { key, modifiers, .. }) = event else {
        return None;
    };
    if status == iced::event::Status::Captured {
        return None;
    }
    let find = match (key, *modifiers) {
        (Key::Named(Named::Enter), m) if m.is_empty() => Find::Next,
        (Key::Named(Named::Enter), m) if m == Modifiers::SHIFT => Find::Prev,
        (Key::Named(Named::ArrowDown), m) if m.is_empty() => Find::Next,
        (Key::Named(Named::ArrowUp), m) if m.is_empty() => Find::Prev,
        _ => return None,
    };
    Some(Message::Chat(Event::Find(find)))
}

/// The bar over the chat: the box, "3 of 12", the threads switch for a chat
/// that has threads, and the buttons.
pub fn bar<'a>(search: &'a Search, threads: bool) -> El<'a> {
    let send = |find: Find| Message::Chat(Event::Find(find));
    let field = text_input(words::SEARCH_CHAT, &search.query)
        .id(INPUT)
        .on_input(move |query| send(Find::Query(query)))
        .size(text_size::LABEL)
        .padding([sp::S4, sp::S8])
        .style(input)
        .width(Fill);
    let mut line = Line::new()
        .spacing(sp::S6)
        .align_y(Center)
        .push(icon(Icon::Search, icon_size::SM, MUTED))
        .push(field);
    let (at, total) = search.count();
    if !search.query.trim().is_empty() {
        let (words, color) = match at {
            _ if total == 0 => (words::SEARCH_NONE.to_owned(), FOUND_HERE),
            Some(at) => (words::search_count(at, total), TEXT_2),
            None => (words::search_count(0, total), TEXT_2),
        };
        line = line.push(text(words).size(text_size::CAPTION).color(color));
    }
    if threads {
        let everywhere = button(text(words::SEARCH_EVERY_THREAD).size(text_size::CAPTION))
            .padding(sp::CHIP)
            .style(nav(search.everywhere))
            .on_press(send(Find::Everywhere(!search.everywhere)));
        line = line.push(tip(everywhere, words::SEARCH_EVERY_THREAD_TIP));
    }
    let any = total > 0;
    let arrow = |which: Icon, find: Find, label: &'a str| {
        let press = button(icon(which, icon_size::SM, MUTED))
            .padding(sp::S4)
            .style(ghost(false))
            .on_press_maybe(any.then(|| send(find)));
        tip(press, label)
    };
    let close = button(icon(Icon::Close, icon_size::SM, MUTED))
        .padding(sp::S4)
        .style(ghost(false))
        .on_press(send(Find::Close));
    line = line
        .push(arrow(Icon::Up, Find::Prev, words::SEARCH_OLDER))
        .push(arrow(Icon::Down, Find::Next, words::SEARCH_NEWER))
        .push(tip(close, words::SEARCH_CLOSE));
    container(line)
        .width(Fill)
        .padding([sp::S6, sp::S12])
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::chat::row::Id;

    /// A search over these messages, one place each, oldest first.
    fn search(messages: &[&str]) -> (Search, Texts) {
        let mut texts = Texts::default();
        let ids = 1..=messages.len() as u64;
        let all: Vec<(Id, bool, &str)> = ids
            .clone()
            .zip(messages)
            .map(|(id, words)| (Id::Entry(id), false, *words))
            .collect();
        texts.sync(all.iter().copied());
        let places = all
            .iter()
            .map(|&(id, plain, words)| {
                let Id::Entry(entry) = id else { unreachable!() };
                Place {
                    key: Key::Entry(entry),
                    thread: Thread::General,
                    fold: None,
                    more: 0,
                    full: crate::ui::chat::text::key(id, plain, words),
                    cut: None,
                }
            })
            .collect();
        let mut search = Search {
            open: true,
            ..Search::default()
        };
        let read = all
            .iter()
            .map(|&(id, plain, words)| {
                let key = crate::ui::chat::text::key(id, plain, words);
                (key, crate::ui::chat::text::lines(plain, words))
            })
            .collect();
        search.index(1, places, read);
        (search, texts)
    }

    #[test]
    fn matches_are_counted_without_case_and_markdown_signs() {
        let (mut search, _) =
            search(&["The **Gift** card", "no match here", "gift, GIFT and gIfT"]);
        search.look_for("gift".to_owned());
        assert_eq!(search.count(), (Some(4), 4), "the newest match first");
        search.look_for("GIFT CARD".to_owned());
        assert_eq!(search.count(), (Some(1), 1));
        search.look_for("nothing".to_owned());
        assert_eq!(search.count(), (None, 0));
        search.look_for("   ".to_owned());
        assert_eq!(search.count(), (None, 0), "only spaces find nothing");
    }

    #[test]
    fn next_and_previous_go_round() {
        let (mut search, _) = search(&["one a", "two a", "three a"]);
        search.look_for("a".to_owned());
        assert_eq!(search.count().0, Some(3));
        search.step(1);
        assert_eq!(search.count().0, Some(1), "past the newest is the oldest");
        search.step(-1);
        assert_eq!(search.count().0, Some(3), "before the oldest is the newest");
        search.step(-1);
        assert_eq!(search.target().unwrap().0.key, Key::Entry(2));
    }

    #[test]
    fn arabic_is_found_with_or_without_its_marks() {
        let (mut search, texts) = search(&["مرحبًا بالعالم", "إصدار جديد", "hello"]);
        // The vowel mark on the word does not hide it.
        search.look_for("مرحبا".to_owned());
        assert_eq!(search.count(), (Some(1), 1));
        // Alef with hamza is found by the bare alef, and the other way round.
        search.look_for("اصدار".to_owned());
        assert_eq!(search.count(), (Some(1), 1));
        search.look_for("أصدار".to_owned());
        assert_eq!(search.count(), (Some(1), 1));
        // The marked words are the right bytes of the line, with the mark.
        search.look_for("مرحبا".to_owned());
        let marks = search.marks();
        let (_, spots) = marks.iter().next().unwrap();
        let line = "مرحبًا بالعالم";
        let (_, range, here) = &spots[0];
        assert_eq!(&line[range.clone()], "مرحبًا");
        assert!(*here);
        drop(texts);
    }

    #[test]
    fn folding_keeps_where_each_letter_came_from() {
        assert_eq!(fold("Hello"), ("hello".to_owned(), None));
        // A letter that grows in lower case maps back to itself.
        let (folded, map) = fold("İx");
        assert_eq!(folded, "i\u{307}x");
        let ranges = spans(&folded, map.as_deref(), "x");
        assert_eq!(ranges, [2..3]);
        // A needle that stops inside the grown letter marks all of it.
        assert_eq!(spans(&folded, map.as_deref(), "i"), [0..2]);
    }

    #[test]
    fn the_match_the_search_is_on_is_marked_and_painted() {
        let (mut search, mut texts) = search(&["a cat", "a cat and a cat"]);
        search.look_for("cat".to_owned());
        assert_eq!(search.count(), (Some(3), 3));
        texts.paint(search.marks());
        let key = search.target().unwrap().0.full;
        let found = texts.found(key);
        assert_eq!(found.len(), 2);
        assert_eq!(found.iter().filter(|(_, _, here)| *here).count(), 1);
        assert!(
            found
                .iter()
                .any(|(_, range, here)| *here && range.start == 12)
        );
        // Closing takes the marks away, and keeps the words for next time.
        search.close();
        texts.paint(search.marks());
        assert!(texts.found(key).is_empty());
        assert_eq!(search.query, "cat");
        assert_eq!(search.count(), (None, 0));
    }

    /// Words in list items, in a link's label and in right-to-left items are
    /// found where they show, past the bullet.
    #[test]
    fn words_in_list_items_and_links_are_found() {
        let english =
            "- buy a **gift** card\n  - or [the gift page](https://x.dev/g)\n3. give a gift";
        let arabic = "- بطاقة الهدية\n  - [الهدية](https://x.dev/ar) الثانية";
        let (mut search, mut texts) = search(&[english, arabic]);
        let spots = |search: &mut Search, texts: &mut Texts, query: &str, source: &str, id| {
            search.look_for(query.to_owned());
            texts.paint(search.marks());
            let key = crate::ui::chat::text::key(Id::Entry(id), false, source);
            let lines = crate::ui::chat::text::lines(false, source);
            let found = texts.found(key);
            let words: Vec<String> = found
                .iter()
                .map(|(line, range, _)| lines[*line].3[range.clone()].to_owned())
                .collect();
            (search.count().1, found, words)
        };
        let (total, found, words) = spots(&mut search, &mut texts, "gift", english, 1);
        assert_eq!(total, 3);
        assert_eq!(words, ["gift", "gift", "gift"]);
        // The second one is in the label of the link, on the second line.
        assert_eq!(found[1].0, 1);
        let (total, _, words) = spots(&mut search, &mut texts, "الهدية", arabic, 2);
        assert_eq!(total, 2);
        assert_eq!(words, ["الهدية", "الهدية"]);
        // The address of a link shows on its button, not in the words, so
        // it is not a hit a person could not see highlighted.
        let (total, _, _) = spots(&mut search, &mut texts, "x.dev/g", english, 1);
        assert_eq!(total, 0);
    }

    /// Words in a coloured code block are found, by the bytes of the code.
    #[test]
    fn words_in_a_code_block_are_found() {
        let source = "Look:\n```rust\nlet cat = \"cat\"; // cat\n```";
        let (mut search, mut texts) = search(&[source]);
        search.look_for("cat".to_owned());
        assert_eq!(search.count(), (Some(3), 3));
        texts.paint(search.marks());
        let key = search.target().unwrap().0.full;
        let line = "let cat = \"cat\"; // cat";
        let found = texts.found(key);
        assert_eq!(found.len(), 3);
        for (_, range, _) in &found {
            assert_eq!(&line[range.clone()], "cat");
        }
    }

    #[test]
    fn the_keys_of_the_bar_leave_a_box_its_own() {
        use iced::event::Status;
        use iced::keyboard::{Event as Keyboard, Key, Location, Modifiers, key::Named};
        let press = |named: Named, modifiers: Modifiers| {
            iced::Event::Keyboard(Keyboard::KeyPressed {
                key: Key::Named(named),
                modified_key: Key::Named(named),
                physical_key: iced::keyboard::key::Physical::Unidentified(
                    iced::keyboard::key::NativeCode::Unidentified,
                ),
                location: Location::Standard,
                modifiers,
                text: None,
                repeat: false,
            })
        };
        let found = |named, modifiers, status| match key(&press(named, modifiers), status) {
            Some(Message::Chat(Event::Find(Find::Next))) => Some(1),
            Some(Message::Chat(Event::Find(Find::Prev))) => Some(-1),
            _ => None,
        };
        let free = Status::Ignored;
        assert_eq!(found(Named::Enter, Modifiers::empty(), free), Some(1));
        assert_eq!(found(Named::Enter, Modifiers::SHIFT, free), Some(-1));
        assert_eq!(found(Named::ArrowDown, Modifiers::empty(), free), Some(1));
        assert_eq!(found(Named::ArrowUp, Modifiers::empty(), free), Some(-1));
        // The chat box took Enter to send: no jump.
        assert_eq!(
            found(Named::Enter, Modifiers::empty(), Status::Captured),
            None
        );
        // Ctrl+Enter holds a message; it is not a search key.
        assert_eq!(found(Named::Enter, Modifiers::CTRL, free), None);
    }
}
