//! The words of the new chat: read-only text editors, so that they can be
//! selected, whose contents are kept between frames.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

use iced::advanced::text::highlighter;
use iced::widget::text_editor::{Action, Content};
use iced::widget::{Column, Row, column, container, row, rule, text};
use iced::{Background, Border, Center, Color, Fill, Font, Padding, font};

use super::Event;
use super::code::{self, Colours, Language, Syntax};
use super::markdown::{self, Block, Line, Link, Mark, Tone};
use super::row::Id;
use crate::Message;
use crate::focus::button;
use crate::icons::{Icon, icon};
use crate::style::{
    BG, BLUE, FOUND, FOUND_HERE, GREEN, LINE, MUTED, TEXT, VIOLET, bold, ghost, line, mix, panel,
};
use crate::style::{alpha, chat_size, code_ink, icon_size, radius, sp, text_size};
use crate::table::Align;
use crate::ui::{El, grid, natural_widths, words_width};
use crate::words;

/// The marked parts of every line of one editor.
pub(super) type Marks = Arc<Vec<Vec<(Range<usize>, Mark)>>>;

/// What a chat search found in one editor: the line, the words in it, and
/// whether it is the match the search is on.
pub type Spots = Arc<Vec<(usize, Range<usize>, bool)>>;

/// One editor's words and their marks.
struct Editor {
    content: Content,
    marks: Marks,
    found: Option<Spots>,
}

impl Editor {
    fn new(words: &str, lines: &[Line]) -> Self {
        Self {
            content: Content::with_text(words),
            marks: Arc::new(lines.iter().map(|line| line.marks.clone()).collect()),
            found: None,
        }
    }
}

/// A block of a message and the editors that show it: one, or a table's
/// cells row by row. A code block also has its language.
struct Part {
    block: Block,
    editors: Vec<Editor>,
    language: Option<Language>,
    /// The links of the block that a click may open.
    links: Vec<Link>,
}

fn part(block: Block, colours: &mut Colours) -> Part {
    let mut language = None;
    let words = editor_words(&block);
    let editors = match &block {
        Block::Heading(_, title) => vec![Editor::new(&words[0], std::slice::from_ref(title))],
        Block::Text(lines) | Block::Quote(lines) => vec![Editor::new(&words[0], lines)],
        Block::Code(info, code) => {
            let named = code::language(info);
            // Coloured once here, and kept: a frame only reads the colours.
            let marks = colours
                .of(&named, code)
                .unwrap_or_else(|| Arc::new(code.split('\n').map(|_| Vec::new()).collect()));
            language = Some(named);
            vec![Editor {
                content: Content::with_text(&words[0]),
                marks,
                found: None,
            }]
        }
        Block::Table(_, rows) => rows
            .iter()
            .flatten()
            .zip(&words)
            .map(|(cell, words)| Editor::new(words, std::slice::from_ref(cell)))
            .collect(),
        Block::Rule => Vec::new(),
    };
    Part {
        links: markdown::links(&block),
        block,
        editors,
        language,
    }
}

/// A message's blocks: the user's words are not read as markdown.
fn blocks_of(plain: bool, source: &str) -> Vec<Block> {
    if plain {
        let lines = source.split('\n').map(|words| Line {
            words: words.trim_end_matches('\r').to_owned(),
            ..Line::default()
        });
        vec![Block::Text(lines.collect())]
    } else {
        markdown::blocks(source)
    }
}

/// The words each editor of a block holds.
fn editor_words(block: &Block) -> Vec<String> {
    let joined = |lines: &[Line]| {
        let words: Vec<&str> = lines.iter().map(|line| line.words.as_str()).collect();
        words.join("\n")
    };
    match block {
        Block::Heading(_, title) => vec![title.words.clone()],
        Block::Text(lines) | Block::Quote(lines) => vec![joined(lines)],
        Block::Code(_, code) => vec![code.clone()],
        Block::Table(_, rows) => rows.iter().flatten().map(|c| c.words.clone()).collect(),
        Block::Rule => Vec::new(),
    }
}

/// The lines of an editor's words, split where the editor splits them: at
/// `\n`, `\r\n`, `\n\r` or a lone `\r`.
fn split_lines(words: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = words;
    while let Some(at) = rest.find(['\r', '\n']) {
        lines.push(&rest[..at]);
        let after = &rest[at..];
        let ending = if after.starts_with("\r\n") || after.starts_with("\n\r") {
            2
        } else {
            1
        };
        rest = &after[ending..];
    }
    if !rest.is_empty() {
        lines.push(rest);
    }
    lines
}

/// The lines of a message's words as its editors show them, without
/// markdown signs: (block, editor, line, words). Read from the words
/// themselves, so a message whose editors are not made (it is off screen)
/// can be searched too.
pub fn lines(plain: bool, source: &str) -> Vec<(usize, usize, usize, String)> {
    let mut all = Vec::new();
    for (at, block) in blocks_of(plain, source).iter().enumerate() {
        for (index, words) in editor_words(block).iter().enumerate() {
            for (line, words) in split_lines(words).into_iter().enumerate() {
                all.push((at, index, line, words.to_owned()));
            }
        }
    }
    all
}

/// Identical messages have independent cursors. The words distinguish the
/// expanded and collapsed versions of one reply.
pub fn key(id: Id, plain: bool, source: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    (id, plain, source).hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
thread_local! {
    /// How many messages had their contents made.
    pub static MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The editor contents of the messages near the screen in the open chat.
#[derive(Default)]
pub struct Texts {
    parts: HashMap<u64, Vec<Part>>,
    // Only one editor can own the selection. Read its words on input, so
    // drawing the Quote button never walks the message's blocks or cells.
    picked: Option<((u64, usize, usize), String)>,
    /// What the search found, by message, block and editor: also in
    /// messages whose editors are not made yet, for when they are.
    found: HashMap<(u64, usize, usize), Spots>,
    /// The colours of code blocks, kept for when they are shown again.
    colours: Colours,
    /// The code block (message, block) whose code was just copied, and
    /// when, for its "Copied" mark.
    pub copied: Option<((u64, usize), std::time::Instant)>,
}

impl Texts {
    /// Makes contents for new words and drops those no longer shown. Only
    /// the messages near the screen are given: making a content lays out
    /// all of its words. The message with the selection is kept, so that
    /// it is not lost by scrolling away.
    pub fn sync<'a>(&mut self, shown: impl Iterator<Item = (Id, bool, &'a str)>) {
        let mut kept = HashMap::new();
        let Self {
            parts,
            found,
            colours,
            ..
        } = self;
        for (id, plain, source) in shown {
            let key = key(id, plain, source);
            kept.entry(key).or_insert_with(|| {
                // Keep the old content, and with it the selection.
                parts.remove(&key).unwrap_or_else(|| {
                    #[cfg(test)]
                    MADE.with(|made| made.set(made.get() + 1));
                    let blocks = blocks_of(plain, source).into_iter();
                    let mut made: Vec<Part> = blocks.map(|block| part(block, colours)).collect();
                    // What a search found before the message came on screen.
                    for (at, part) in made.iter_mut().enumerate() {
                        for (index, editor) in part.editors.iter_mut().enumerate() {
                            editor.found = found.get(&(key, at, index)).cloned();
                        }
                    }
                    made
                })
            });
        }
        if let Some(((picked, _, _), _)) = &self.picked
            && !kept.contains_key(picked)
            && let Some(old) = self.parts.remove(picked)
        {
            kept.insert(*picked, old);
        }
        self.parts = kept;
    }

    /// How many messages have their contents made.
    #[cfg(test)]
    pub fn made(&self) -> usize {
        self.parts.len()
    }

    /// Whether the message with this text key has its contents made.
    #[cfg(test)]
    pub fn has(&self, key: u64) -> bool {
        self.parts.contains_key(&key)
    }

    fn editor(&mut self, (key, part, index): (u64, usize, usize)) -> Option<&mut Content> {
        let parts = self.parts.get_mut(&key)?;
        Some(&mut parts.get_mut(part)?.editors.get_mut(index)?.content)
    }

    /// Moves the cursor or the selection. Edits are ignored: the text is
    /// there to be read.
    pub fn perform(&mut self, key: u64, part: usize, editor: usize, action: Action) {
        if action.is_edit() {
            return;
        }
        let at = (key, part, editor);
        if matches!(action, Action::Scroll { .. }) {
            if let Some(content) = self.editor(at) {
                content.perform(action);
            }
            return;
        }
        if self.picked.as_ref().is_some_and(|(old, _)| *old != at) {
            self.deselect();
        }
        if let Some(content) = self.editor(at) {
            content.perform(action);
            self.picked = content.selection().map(|words| (at, words));
        }
    }

    /// Marks what a search found, by message, block and editor; the marks of
    /// the search before go. Messages not made yet get theirs when they are.
    pub fn paint(&mut self, found: HashMap<(u64, usize, usize), Spots>) {
        for at in std::mem::take(&mut self.found).into_keys() {
            if let Some(editor) = self.editor_at(at) {
                editor.found = None;
            }
        }
        for (&at, spots) in &found {
            if let Some(editor) = self.editor_at(at) {
                editor.found = Some(spots.clone());
            }
        }
        self.found = found;
    }

    fn editor_at(&mut self, (key, part, index): (u64, usize, usize)) -> Option<&mut Editor> {
        self.parts
            .get_mut(&key)?
            .get_mut(part)?
            .editors
            .get_mut(index)
    }

    #[cfg(test)]
    pub fn found(&self, key: u64) -> Vec<(usize, Range<usize>, bool)> {
        let parts = self.parts.get(&key).into_iter().flatten();
        let editors = parts.flat_map(|part| &part.editors);
        editors
            .filter_map(|editor| editor.found.as_deref())
            .flatten()
            .cloned()
            .collect()
    }

    pub fn selected(&self, key: u64) -> Option<&str> {
        let ((owner, _, _), words) = self.picked.as_ref()?;
        (*owner == key && !words.trim().is_empty()).then_some(words)
    }

    #[cfg(test)]
    pub fn holds(&self, source: &str) -> bool {
        self.parts
            .values()
            .flatten()
            .flat_map(|part| &part.editors)
            .any(|editor| editor.content.text() == source)
    }

    pub fn deselect(&mut self) {
        if let Some((at, _)) = self.picked.take()
            && let Some(content) = self.editor(at)
        {
            content.perform(Action::Move(
                iced::widget::text_editor::Motion::DocumentStart,
            ));
        }
    }

    /// A message's blocks; plain text while they are not made yet.
    pub fn show<'a>(&'a self, key: u64, source: &'a str, ink: Ink) -> El<'a> {
        let Some(parts) = self.parts.get(&key) else {
            return text(source)
                .size(ink.size)
                .color(ink.color)
                .shaping(text::Shaping::Advanced)
                .into();
        };
        let blocks = parts.iter().enumerate().map(|(at, part)| {
            let copied = self.copied.is_some_and(|(block, _)| block == (key, at));
            block(key, at, part, ink, copied)
        });
        Column::with_children(blocks).spacing(sp::S8).into()
    }
}

/// The look of a run of words.
#[derive(Clone, Copy)]
pub struct Ink {
    pub size: f32,
    pub color: Color,
    pub font: Font,
    pub line_height: f32,
}

impl Default for Ink {
    fn default() -> Self {
        Self {
            size: text_size::LABEL,
            color: TEXT,
            font: Font::DEFAULT,
            line_height: 1.45,
        }
    }
}

/// How a run of words is painted: as its markdown marks it, or as a match of
/// the chat search (`true` for the one the search is on) over the mark the
/// words had, so a found word in code stays in code's font. The flag is for
/// a whole code block, whose words are all in the monospace font.
#[derive(Clone, Copy)]
enum Paint {
    Mark(Mark),
    Found(bool, Mark, bool),
}

fn format(paint: &Paint, _: &iced::Theme) -> highlighter::Format<Font> {
    let (mark, found, mono) = match paint {
        Paint::Mark(mark) => (mark, None, false),
        Paint::Found(here, mark, mono) => (mark, Some(*here), *mono),
    };
    let mut font = if mark.tone == Tone::Code || mono {
        Font::MONOSPACE
    } else {
        Font::DEFAULT
    };
    if mark.bold {
        font.weight = font::Weight::Bold;
    }
    if mark.italic {
        font.style = font::Style::Italic;
    }
    let color = match mark.tone {
        Tone::Words => mark.bold.then_some(TEXT),
        Tone::Code => Some(mix(VIOLET, TEXT, 0.45)),
        Tone::Link => Some(BLUE),
        Tone::Address => Some(MUTED),
        Tone::Bullet => Some(VIOLET),
        Tone::Syntax(syntax) => Some(syntax_color(syntax)),
    };
    let styled = mark.bold || mark.italic || mark.tone == Tone::Code;
    let Some(here) = found else {
        return highlighter::Format {
            color,
            font: styled.then_some(font),
        };
    };
    // The match the search is on is bold; the font stays otherwise.
    if here {
        font.weight = font::Weight::Bold;
    }
    highlighter::Format {
        color: Some(if here { FOUND_HERE } else { FOUND }),
        font: (styled || here).then_some(font),
    }
}

fn syntax_color(syntax: Syntax) -> Color {
    match syntax {
        Syntax::Comment => code_ink::COMMENT,
        Syntax::Keyword => code_ink::KEYWORD,
        Syntax::Quoted => code_ink::QUOTED,
        Syntax::Number => code_ink::NUMBER,
        Syntax::Function => code_ink::FUNCTION,
        Syntax::Type => code_ink::TYPE,
        Syntax::Key => code_ink::KEY,
        Syntax::Added => code_ink::ADDED,
        Syntax::Removed => code_ink::REMOVED,
        Syntax::Meta => code_ink::META,
    }
}

/// Hands an editor the marks of its words, line by line, and what a search
/// found over them.
struct Painter {
    marks: Marks,
    found: Option<Spots>,
    /// The words are code in a block: a found word keeps the code font.
    mono: bool,
    line: usize,
}

impl iced::advanced::text::Highlighter for Painter {
    /// The message and editor first: a widget that is reused for other words
    /// then paints them anew.
    type Settings = (u64, usize, usize, Marks, Option<Spots>, bool);
    type Highlight = Paint;
    type Iterator<'a> = std::vec::IntoIter<(Range<usize>, Paint)>;

    fn new(settings: &Self::Settings) -> Self {
        Self {
            marks: settings.3.clone(),
            found: settings.4.clone(),
            mono: settings.5,
            line: 0,
        }
    }

    fn update(&mut self, settings: &Self::Settings) {
        *self = Self::new(settings);
    }

    fn change_line(&mut self, line: usize) {
        self.line = self.line.min(line);
    }

    fn highlight_line(&mut self, _line: &str) -> Self::Iterator<'_> {
        let marks = self.marks.get(self.line).map(Vec::as_slice).unwrap_or(&[]);
        let mut paints: Vec<_> = marks
            .iter()
            .map(|(range, mark)| (range.clone(), Paint::Mark(*mark)))
            .collect();
        // Later runs win where they overlap: the found words come last, in
        // the font of the words they start in.
        let found = self.found.as_deref().into_iter().flatten();
        paints.extend(
            found
                .filter(|(line, _, _)| *line == self.line)
                .map(|(_, range, here)| {
                    let base = marks
                        .iter()
                        .find(|(marked, _)| marked.contains(&range.start))
                        .map_or_else(Mark::default, |(_, mark)| *mark);
                    (range.clone(), Paint::Found(*here, base, self.mono))
                }),
        );
        self.line += 1;
        paints.into_iter()
    }

    fn current_line(&self) -> usize {
        self.line
    }
}

/// Words that can be selected with the mouse and copied with Ctrl+C: a text
/// editor with no frame, as tall as its words, that takes no edits.
fn selectable<'a>(
    key: u64,
    part: usize,
    at: usize,
    editor: &'a Editor,
    ink: Ink,
) -> iced::widget::TextEditor<'a, impl iced::advanced::text::Highlighter, Message> {
    iced::widget::text_editor(&editor.content)
        .on_action(move |action| Message::Chat(Event::Select(key, part, at, action)))
        .highlight_with::<Painter>(
            (
                key,
                part,
                at,
                editor.marks.clone(),
                editor.found.clone(),
                ink.font == Font::MONOSPACE,
            ),
            format,
        )
        .size(ink.size)
        .font(ink.font)
        .line_height(ink.line_height)
        .padding(0)
        .style(move |theme, status| {
            let mut look = iced::widget::text_editor::default(theme, status);
            look.background = Background::Color(Color::TRANSPARENT);
            look.border = Border::default();
            look.value = ink.color;
            look.selection = crate::style::CHAT_SELECTION;
            look
        })
}

/// A block with its links under it, one button each: Tab reaches them, and
/// Enter or a click opens the address in the browser. A button shows where it
/// goes (the host in punycode), with the whole address on hover; past
/// `MOST_LINKS` the rest are counted, so a long list of links stays short
/// (Copy still gives every one).
fn block<'a>(key: u64, at: usize, part: &'a Part, ink: Ink, copied: bool) -> El<'a> {
    let body = body(key, at, part, ink, copied);
    if part.links.is_empty() {
        return body;
    }
    let buttons = part
        .links
        .iter()
        .take(MOST_LINKS)
        .enumerate()
        .map(|(index, link)| {
            let whole = markdown::shown(&link.address);
            let label: String = if whole.chars().count() > LINK_CHARS {
                let cut: String = whole.chars().take(LINK_CHARS).collect();
                format!("{}…", cut.trim_end())
            } else {
                whole.clone()
            };
            let tip: String = whole.chars().take(TIP_CHARS).collect();
            let control = button(
                row![
                    icon(Icon::Open, icon_size::XS, BLUE),
                    text(label)
                        .size(text_size::CAPTION)
                        .color(BLUE)
                        .shaping(text::Shaping::Advanced)
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(sp::S4)
                .align_y(Center),
            )
            .padding(sp::CHIP)
            .style(ghost(false))
            .id(format!("chat-link-{key}-{at}-{index}"))
            .on_press(Message::Chat(Event::OpenLink(link.address.clone())));
            crate::ui::tip(control, tip)
        });
    let more = part.links.len().saturating_sub(MOST_LINKS);
    let more = (more > 0).then(|| {
        container(
            text(words::more_links(more))
                .size(text_size::CAPTION)
                .color(MUTED),
        )
        .padding(sp::CHIP)
        .into()
    });
    let buttons = buttons.chain(more);
    column![body, Row::with_children(buttons).spacing(sp::S4).wrap()]
        .spacing(sp::S4)
        .into()
}

/// The longest address a link button shows.
const LINK_CHARS: usize = 40;
/// The longest address its tooltip shows.
const TIP_CHARS: usize = 300;
/// The most link buttons under one block.
const MOST_LINKS: usize = 6;

fn body<'a>(key: u64, at: usize, part: &'a Part, ink: Ink, copied: bool) -> El<'a> {
    let first = || selectable(key, at, 0, &part.editors[0], ink);
    match &part.block {
        Block::Heading(level, _) => {
            let size = match level {
                1 => 17.0,
                2 => 15.5,
                _ => 14.0,
            };
            let ink = Ink {
                size,
                color: TEXT,
                font: bold(),
                ..ink
            };
            selectable(key, at, 0, &part.editors[0], ink).into()
        }
        Block::Text(_) => first().into(),
        Block::Quote(_) => {
            let ink = Ink {
                color: MUTED,
                ..ink
            };
            // A bar down the left side.
            container(
                container(selectable(key, at, 0, &part.editors[0], ink))
                    .width(Fill)
                    .padding([sp::S2, sp::S10])
                    .style(panel(BG, BG, 0.0)),
            )
            .padding(Padding::ZERO.left(chat_size::QUOTE_BAR))
            .style(panel(
                MUTED.scale_alpha(alpha::BAR),
                Color::TRANSPARENT,
                radius::XS,
            ))
            .into()
        }
        Block::Code(_, code) => {
            let label = part.language.as_ref().map_or("Code", |named| &named.label);
            let head = row![
                text(label)
                    .size(text_size::CAPTION)
                    .color(MUTED)
                    .width(Fill),
                copy_code(key, at, code, copied)
            ]
            .align_y(Center);
            let ink = Ink {
                size: text_size::CAPTION,
                color: code_ink::PLAIN,
                font: Font::MONOSPACE,
                line_height: 1.3,
            };
            container(column![
                container(head).padding(sp::CHIP),
                rule::horizontal(1).style(line),
                container(selectable(key, at, 0, &part.editors[0], ink)).padding(sp::S10),
            ])
            .width(Fill)
            .padding(sp::HAIR)
            .style(panel(BG, LINE, radius::MD))
            .into()
        }
        Block::Table(align, rows) => table(key, at, align, rows, &part.editors, ink),
        Block::Rule => rule::horizontal(1).style(line).into(),
    }
}

/// The Copy button of a code block: Tab reaches it, and it says "Copied" for
/// a moment after a press.
fn copy_code<'a>(key: u64, at: usize, code: &str, copied: bool) -> El<'a> {
    let (glyph, said, ink) = if copied {
        (Icon::CheckCircle, words::COPIED, GREEN)
    } else {
        (Icon::Copy, words::COPY_CODE, MUTED)
    };
    button(
        row![
            icon(glyph, icon_size::XS, ink),
            text(said).size(text_size::CAPTION).color(ink),
        ]
        .spacing(sp::S4)
        .align_y(Center),
    )
    .padding(sp::CHIP)
    .style(ghost(false))
    // The ring stays on the button when it turns to "Copied".
    .id(format!("copy-code-{key}-{at}"))
    .on_press(Message::Chat(Event::CopyCode(key, at, code.to_owned())))
    .into()
}

/// A table whose cells can each be selected.
fn table<'a>(
    key: u64,
    at: usize,
    align: &'a [Align],
    rows: &'a [Vec<Line>],
    editors: &'a [Editor],
    ink: Ink,
) -> El<'a> {
    // Bold and code are wider than plain words, so they are measured as such.
    let font = |row: usize, cell: &Line| {
        if cell.marks.iter().any(|(_, mark)| mark.tone == Tone::Code) {
            Font::MONOSPACE
        } else if row == 0 || cell.marks.iter().any(|(_, mark)| mark.bold) {
            bold()
        } else {
            Font::DEFAULT
        }
    };
    let natural = natural_widths(
        align.len(),
        rows.iter().enumerate().flat_map(|(row, cells)| {
            cells
                .iter()
                .map(move |cell| (cell.words.as_str(), font(row, cell)))
        }),
    );
    grid(
        align.to_vec(),
        natural,
        rows.len(),
        move |row, column, width| {
            let index = row * align.len() + column;
            let cell = &rows[row][column];
            // A right or centred cell is only as wide as its words, so that
            // the table can place it.
            let width = match align[column] {
                Align::Left => width,
                _ => words_width(&cell.words, ink.size, font(row, cell), width).min(width),
            };
            let ink = if row == 0 {
                Ink {
                    color: TEXT,
                    font: bold(),
                    ..ink
                }
            } else {
                ink
            };
            selectable(key, at, index, &editors[index], ink)
                .width(width)
                .into()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::widget::text_editor::{Action, Edit, Motion};

    #[test]
    fn words_can_be_selected_but_not_changed() {
        let mut texts = Texts::default();
        let source = "**Plan**\n\n| a | b |\n|---|---|\n| 1 | 2 |";
        texts.sync([(Id::Entry(1), false, source)].into_iter());
        let key = key(Id::Entry(1), false, source);
        texts.perform(key, 0, 0, Action::SelectAll);
        texts.perform(key, 0, 0, Action::Edit(Edit::Delete));
        let editor = &texts.parts[&key][0].editors[0];
        assert_eq!(editor.content.selection().as_deref(), Some("Plan"));
        assert_eq!(editor.content.text(), "Plan");
        // The cells of the table are editors of their own.
        texts.perform(key, 1, 3, Action::Select(Motion::DocumentEnd));
        let cell = &texts.parts[&key][1].editors[3];
        assert_eq!(cell.content.selection().as_deref(), Some("2"));
        // A sync keeps the selection; plain words are not read as markdown.
        texts.sync([(Id::Entry(1), false, source), (Id::Entry(2), true, "**x**")].into_iter());
        assert!(
            texts.parts[&key][0].editors[0]
                .content
                .selection()
                .is_none()
        );
        assert_eq!(texts.selected(key), Some("2"));
        let plain = &texts.parts[&super::key(Id::Entry(2), true, "**x**")][0].editors[0];
        assert_eq!(plain.content.text(), "**x**");
    }

    #[test]
    fn quote_selection_takes_only_the_selected_words_of_a_sent_reply() {
        use iced_test::Simulator;
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let agent = &mut app.state.projects[0].agents[1];
        agent.busy = false;
        agent.transcript.clear();
        agent.push(crate::model::Who::User, "> Previous\n\nYes please");
        let id = agent.transcript[0].id;
        let lead = agent.id;
        let _ = app.update(Message::SelectAgent(lead));
        let key = key(Id::Entry(id), true, "Yes please");
        for _ in 0..3 {
            let _ = app.update(Message::Chat(Event::Select(
                key,
                0,
                0,
                Action::Select(Motion::Right),
            )));
        }
        let size = iced::Size::new(1024.0, 768.0);
        let mut screen = Simulator::with_size(iced::Settings::default(), size, app.view());
        screen
            .click(crate::words::QUOTE_SELECTION)
            .expect("selection button");
        let messages: Vec<_> = screen.into_messages().collect();
        for message in messages {
            let _ = app.update(message);
        }
        assert_eq!(app.quote_here(), Some("Yes"));
        assert_eq!(app.chat_rows.texts.selected(key), None);
    }

    /// A code block is coloured when its message is first shown, and the
    /// colours are kept when it leaves the screen and comes back.
    #[test]
    fn code_is_coloured_once() {
        let mut texts = Texts::default();
        let source = "Look:\n```rust\nfn main() {}\n```";
        let marks = |texts: &Texts| {
            let part = &texts.parts[&key(Id::Entry(1), false, source)][1];
            assert_eq!(
                part.language.as_ref().map(|l| l.label.as_str()),
                Some("Rust")
            );
            part.editors[0].marks.clone()
        };
        texts.sync([(Id::Entry(1), false, source)].into_iter());
        let first = marks(&texts);
        assert!(
            first[0]
                .iter()
                .any(|(_, mark)| matches!(mark.tone, Tone::Syntax(_)))
        );
        texts.sync(std::iter::empty());
        texts.sync([(Id::Entry(1), false, source)].into_iter());
        assert!(Arc::ptr_eq(&first, &marks(&texts)));
        // The same code in another message is not read again either.
        texts.sync([(Id::Entry(2), false, source)].into_iter());
        assert_eq!(texts.colours.reads, 1);
        // An unknown language is plain.
        let plain = "```brainfuck\n+[-]\n```";
        texts.sync([(Id::Entry(3), false, plain)].into_iter());
        let part = &texts.parts[&key(Id::Entry(3), false, plain)][0];
        assert!(part.editors[0].marks.iter().all(Vec::is_empty));
        assert_eq!(part.editors[0].content.text(), "+[-]");
    }

    /// A word a search found in code keeps the code font, whatever colour
    /// the grammar gave it: the match, and the match the search is on.
    #[test]
    fn found_words_in_code_stay_in_the_code_font() {
        let theme = iced::Theme::Dark;
        let mark = Mark {
            tone: Tone::Syntax(Syntax::Keyword),
            ..Mark::default()
        };
        for base in [mark, Mark::default()] {
            let near = format(&Paint::Found(false, base, true), &theme);
            assert_eq!(near.color, Some(FOUND));
            assert_eq!(near.font, None, "the editor's own font stays");
            let here = format(&Paint::Found(true, base, true), &theme);
            assert_eq!(here.color, Some(FOUND_HERE));
            let font = here.font.expect("bold");
            assert_eq!(font.family, Font::MONOSPACE.family);
            assert_eq!(font.weight, font::Weight::Bold);
        }
        // Words that are not code are in the chat's font.
        let words = format(&Paint::Found(true, Mark::default(), false), &theme);
        assert_eq!(words.font.expect("bold").family, Font::DEFAULT.family);
        // And a coloured word keeps its colour when nothing was found.
        let plain = format(&Paint::Mark(mark), &theme);
        assert_eq!(plain.color, Some(code_ink::KEYWORD));
    }

    /// Copy code puts the code on the clipboard exactly as written: no
    /// fence, no language, the same spaces. It then says "Copied".
    #[test]
    fn copy_code_takes_the_exact_code() {
        use iced_test::Simulator;
        let code = "  fn main() {\n\tlet a = \"x\";  \n}\n";
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let agent = &mut app.state.projects[0].agents[1];
        agent.busy = false;
        agent.transcript.clear();
        agent.push(
            crate::model::Who::Agent,
            format!("Here:\n```rust title=x\n{code}```"),
        );
        let lead = agent.id;
        let _ = app.update(Message::SelectAgent(lead));
        let size = iced::Size::new(1024.0, 768.0);
        let mut screen = Simulator::with_size(iced::Settings::default(), size, app.view());
        screen.find("Rust").expect("language label");
        screen.click(words::COPY_CODE).expect("copy button");
        let messages: Vec<_> = screen.into_messages().collect();
        let copy = messages
            .iter()
            .find(|message| matches!(message, Message::Chat(Event::CopyCode(..))))
            .cloned();
        let Some(Message::Chat(Event::CopyCode(key, part, copied))) = copy.clone() else {
            panic!("{messages:?}");
        };
        assert_eq!(copied, code.trim_end_matches('\n'));
        let _ = app.update(copy.expect("copy"));
        Simulator::with_size(iced::Settings::default(), size, app.view())
            .find(words::COPIED)
            .expect("copied mark");
        // The moment is not over yet.
        let _ = app.update(Message::Chat(Event::CopyShown));
        assert!(
            app.chat_rows
                .texts
                .copied
                .is_some_and(|(at, _)| at == (key, part))
        );
    }

    /// A link of a message is a button under its words: a click (or Enter on
    /// the focused button) sends its address, and an address that may not be
    /// opened has no button.
    #[test]
    fn a_link_in_a_message_is_a_button_that_sends_its_address() {
        use iced_test::Simulator;
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let agent = &mut app.state.projects[0].agents[1];
        agent.busy = false;
        agent.transcript.clear();
        agent.push(
            crate::model::Who::Agent,
            "- read [the PR](https://x.dev/pr/1)\n- never [run this](javascript:alert(1))\n\
             - [open this](file:///C:/Windows/win.ini)",
        );
        let lead = agent.id;
        let _ = app.update(Message::SelectAgent(lead));
        let size = iced::Size::new(1024.0, 768.0);
        let mut screen = Simulator::with_size(iced::Settings::default(), size, app.view());
        assert!(screen.find("run this").is_err(), "no button for a bad link");
        assert!(screen.find("open this").is_err(), "no button for a file");
        // The button names where it goes; the words name the link once.
        assert!(
            screen.find("x.dev/pr/1").is_ok(),
            "the button shows the address"
        );
        screen.click("x.dev/pr/1").expect("link button");
        let messages: Vec<_> = screen.into_messages().collect();
        let sent: Vec<&str> = messages
            .iter()
            .filter_map(|message| match message {
                Message::Chat(Event::OpenLink(address)) => Some(address.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(sent, ["https://x.dev/pr/1"]);
    }

    /// What Quote takes: the words selected in a message, and only the newest
    /// selection, since an older one is no longer drawn.
    #[test]
    fn only_the_newest_selection_is_taken() {
        let mut texts = Texts::default();
        let source = "Same reply";
        let one = key(Id::Entry(1), false, source);
        let two = key(Id::Entry(2), false, source);
        texts.sync([1, 2].into_iter().map(|id| (Id::Entry(id), false, source)));
        texts.perform(one, 0, 0, Action::SelectAll);
        assert_eq!(texts.selected(one), Some(source));
        assert_eq!(texts.selected(two), None);
        texts.perform(two, 0, 0, Action::Select(Motion::Right));
        assert_eq!(texts.selected(one), None, "the old one ended");
        assert_eq!(texts.selected(two), Some("S"));
        texts.deselect();
        assert_eq!(texts.selected(two), None);
    }
}
