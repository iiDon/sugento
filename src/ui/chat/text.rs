//! The words of the new chat: read-only text editors, so that they can be
//! selected, whose contents are kept between frames.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

use iced::advanced::text::highlighter;
use iced::widget::text_editor::{Action, Content};
use iced::widget::{Column, column, container, row, rule, text};
use iced::{Background, Border, Color, Fill, Font, Padding, font};

use super::Event;
use super::markdown::{self, Block, Line, Mark, Tone};
use super::row::Id;
use crate::Message;
use crate::style::{
    BG, BLUE, FOUND, FOUND_HERE, LINE, MUTED, TEXT, VIOLET, bold, line, mix, panel,
};
use crate::style::{alpha, radius, sp, text_size};
use crate::table::Align;
use crate::ui::{El, copy_button, grid, natural_widths, words_width};

/// The marked parts of every line of one editor.
type Marks = Arc<Vec<Vec<(Range<usize>, Mark)>>>;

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
    fn new(lines: &[Line]) -> Self {
        let words: Vec<&str> = lines.iter().map(|line| line.words.as_str()).collect();
        Self {
            content: Content::with_text(&words.join("\n")),
            marks: Arc::new(lines.iter().map(|line| line.marks.clone()).collect()),
            found: None,
        }
    }
}

/// A block of a message and the editors that show it: one, or a table's
/// cells row by row.
struct Part {
    block: Block,
    editors: Vec<Editor>,
}

fn part(block: Block) -> Part {
    let editors = match &block {
        Block::Heading(_, title) => vec![Editor::new(std::slice::from_ref(title))],
        Block::Text(lines) | Block::Quote(lines) => vec![Editor::new(lines)],
        Block::Code(_, code) => {
            let lines: Vec<Line> = code
                .split('\n')
                .map(|words| Line {
                    words: words.to_owned(),
                    marks: Vec::new(),
                })
                .collect();
            vec![Editor::new(&lines)]
        }
        Block::Table(_, rows) => rows
            .iter()
            .flatten()
            .map(|cell| Editor::new(std::slice::from_ref(cell)))
            .collect(),
        Block::Rule => Vec::new(),
    };
    Part { block, editors }
}

/// Identical messages have independent cursors. The words distinguish the
/// expanded and collapsed versions of one reply.
pub fn key(id: Id, plain: bool, source: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    (id, plain, source).hash(&mut hasher);
    hasher.finish()
}

/// The editor contents of the messages in the open chat.
#[derive(Default)]
pub struct Texts {
    parts: HashMap<u64, Vec<Part>>,
    // Only one editor can own the selection. Read its words on input, so
    // drawing the Quote button never walks the message's blocks or cells.
    picked: Option<((u64, usize, usize), String)>,
    /// The editors a search marked words in.
    painted: Vec<(u64, usize, usize)>,
}

impl Texts {
    /// Makes contents for new words and drops those no longer shown.
    pub fn sync<'a>(&mut self, shown: impl Iterator<Item = (Id, bool, &'a str)>) {
        let mut kept = HashMap::new();
        for (id, plain, source) in shown {
            let key = key(id, plain, source);
            kept.entry(key).or_insert_with(|| {
                // Keep the old content, and with it the selection.
                self.parts.remove(&key).unwrap_or_else(|| {
                    if plain {
                        let lines = source.split('\n').map(|words| Line {
                            words: words.trim_end_matches('\r').to_owned(),
                            marks: Vec::new(),
                        });
                        vec![part(Block::Text(lines.collect()))]
                    } else {
                        markdown::blocks(source).into_iter().map(part).collect()
                    }
                })
            });
        }
        self.parts = kept;
        self.picked = self
            .picked
            .take()
            .filter(|((key, _, _), _)| self.parts.contains_key(key));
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

    /// The lines of a message's words as its editors show them, without
    /// markdown signs: (block, editor, line, words). None while the words
    /// are not made yet.
    pub fn lines(&self, key: u64) -> Option<Vec<(usize, usize, usize, String)>> {
        let parts = self.parts.get(&key)?;
        let mut all = Vec::new();
        for (at, part) in parts.iter().enumerate() {
            for (index, editor) in part.editors.iter().enumerate() {
                for (line, words) in editor.content.lines().enumerate() {
                    all.push((at, index, line, words.text.into_owned()));
                }
            }
        }
        Some(all)
    }

    /// Marks what a search found, by message, block and editor; the marks of
    /// the search before go.
    pub fn paint(&mut self, found: HashMap<(u64, usize, usize), Spots>) {
        for at in std::mem::take(&mut self.painted) {
            if let Some(editor) = self.editor_at(at) {
                editor.found = None;
            }
        }
        for (at, spots) in found {
            if let Some(editor) = self.editor_at(at) {
                editor.found = Some(spots);
                self.painted.push(at);
            }
        }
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
        let blocks = parts
            .iter()
            .enumerate()
            .map(|(at, part)| block(key, at, part, ink));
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
/// words had, so a found word in code stays in code's font.
#[derive(Clone, Copy)]
enum Paint {
    Mark(Mark),
    Found(bool, Mark),
}

fn format(paint: &Paint, _: &iced::Theme) -> highlighter::Format<Font> {
    let (mark, found) = match paint {
        Paint::Mark(mark) => (mark, None),
        Paint::Found(here, mark) => (mark, Some(*here)),
    };
    let mut font = if mark.tone == Tone::Code {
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

/// Hands an editor the marks of its words, line by line, and what a search
/// found over them.
struct Painter {
    marks: Marks,
    found: Option<Spots>,
    line: usize,
}

impl iced::advanced::text::Highlighter for Painter {
    /// The message and editor first: a widget that is reused for other words
    /// then paints them anew.
    type Settings = (u64, usize, usize, Marks, Option<Spots>);
    type Highlight = Paint;
    type Iterator<'a> = std::vec::IntoIter<(Range<usize>, Paint)>;

    fn new(settings: &Self::Settings) -> Self {
        Self {
            marks: settings.3.clone(),
            found: settings.4.clone(),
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
                    (range.clone(), Paint::Found(*here, base))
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
            (key, part, at, editor.marks.clone(), editor.found.clone()),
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

fn block<'a>(key: u64, at: usize, part: &'a Part, ink: Ink) -> El<'a> {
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
            .padding(Padding::ZERO.left(sp::S4))
            .style(panel(
                VIOLET.scale_alpha(alpha::BAR),
                Color::TRANSPARENT,
                radius::XS,
            ))
            .into()
        }
        Block::Code(language, code) => {
            let name = if language.is_empty() {
                "code"
            } else {
                language
            };
            let head = row![
                text(name).size(text_size::CAPTION).color(MUTED).width(Fill),
                copy_button(code)
            ]
            .align_y(iced::Center);
            let ink = Ink {
                size: text_size::CAPTION,
                color: mix(VIOLET, TEXT, 0.6),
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
