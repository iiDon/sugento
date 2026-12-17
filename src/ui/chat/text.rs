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
use crate::Message;
use crate::style::{BG, BLUE, LINE, MUTED, TEXT, VIOLET, bold, line, mix, panel};
use crate::table::Align;
use crate::ui::{El, copy_button, grid, natural_widths, words_width};

/// The marked parts of every line of one editor.
type Marks = Arc<Vec<Vec<(Range<usize>, Mark)>>>;

/// One editor's words and their marks.
struct Editor {
    content: Content,
    marks: Marks,
}

impl Editor {
    fn new(lines: &[Line]) -> Self {
        let words: Vec<&str> = lines.iter().map(|line| line.words.as_str()).collect();
        Self {
            content: Content::with_text(&words.join("\n")),
            marks: Arc::new(lines.iter().map(|line| line.marks.clone()).collect()),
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

/// Names a message by its words, so that its selection stays while the chat
/// grows. `plain` words are shown as typed.
pub fn key(plain: bool, source: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    (plain, source).hash(&mut hasher);
    hasher.finish()
}

/// The editor contents of the messages in the open chat.
#[derive(Default)]
pub struct Texts(HashMap<u64, Vec<Part>>);

impl Texts {
    /// Makes contents for new words and drops those no longer shown.
    pub fn sync<'a>(&mut self, shown: impl Iterator<Item = (bool, &'a str)>) {
        let mut kept = HashMap::new();
        for (plain, source) in shown {
            let key = key(plain, source);
            kept.entry(key).or_insert_with(|| {
                // Keep the old content, and with it the selection.
                self.0.remove(&key).unwrap_or_else(|| {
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
        self.0 = kept;
    }

    /// Moves the cursor or the selection. Edits are ignored: the text is
    /// there to be read.
    pub fn perform(&mut self, key: u64, part: usize, editor: usize, action: Action) {
        if action.is_edit() {
            return;
        }
        // A new selection somewhere ends the old one, which is no longer drawn
        // and so must not be what Quote takes.
        if matches!(
            action,
            Action::Click(_) | Action::SelectWord | Action::SelectLine | Action::SelectAll
        ) {
            self.deselect_but(Some((key, part, editor)));
        }
        if let Some(editor) = self
            .0
            .get_mut(&key)
            .and_then(|parts| parts.get_mut(part))
            .and_then(|part| part.editors.get_mut(editor))
        {
            editor.content.perform(action);
        }
    }

    /// The words selected in a message, when there are any.
    pub fn selected(&self, plain: bool, source: &str) -> Option<String> {
        let parts = self.0.get(&key(plain, source))?;
        let picked: Vec<String> = parts
            .iter()
            .flat_map(|part| &part.editors)
            .filter_map(|editor| editor.content.selection())
            .filter(|words| !words.trim().is_empty())
            .collect();
        (!picked.is_empty()).then(|| picked.join("\n"))
    }

    /// Whether these words are shown as selectable text.
    #[cfg(test)]
    pub fn holds(&self, plain: bool, source: &str) -> bool {
        self.0.contains_key(&key(plain, source))
    }

    /// Ends every selection.
    pub fn deselect(&mut self) {
        self.deselect_but(None);
    }

    /// Ends every selection but the one in `keep` (message, block, editor).
    fn deselect_but(&mut self, keep: Option<(u64, usize, usize)>) {
        for (&key, parts) in &mut self.0 {
            for (at, part) in parts.iter_mut().enumerate() {
                for (index, editor) in part.editors.iter_mut().enumerate() {
                    if keep != Some((key, at, index)) && editor.content.selection().is_some() {
                        let start = iced::widget::text_editor::Motion::DocumentStart;
                        editor.content.perform(Action::Move(start));
                    }
                }
            }
        }
    }

    /// A message's blocks; plain text while they are not made yet.
    pub fn show<'a>(&'a self, plain: bool, source: &'a str, ink: Ink) -> El<'a> {
        let key = key(plain, source);
        let Some(parts) = self.0.get(&key) else {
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
        Column::with_children(blocks).spacing(8).into()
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
            size: 13.0,
            color: TEXT,
            font: Font::DEFAULT,
            line_height: 1.45,
        }
    }
}

fn format(mark: &Mark, _: &iced::Theme) -> highlighter::Format<Font> {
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
    highlighter::Format {
        color,
        font: styled.then_some(font),
    }
}

/// Hands an editor the marks of its words, line by line.
struct Painter {
    marks: Marks,
    line: usize,
}

impl iced::advanced::text::Highlighter for Painter {
    /// The message and editor first: a widget that is reused for other words
    /// then paints them anew.
    type Settings = (u64, usize, usize, Marks);
    type Highlight = Mark;
    type Iterator<'a> = std::vec::IntoIter<(Range<usize>, Mark)>;

    fn new(settings: &Self::Settings) -> Self {
        Self {
            marks: settings.3.clone(),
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
        let marks = self.marks.get(self.line).cloned().unwrap_or_default();
        self.line += 1;
        marks.into_iter()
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
        .highlight_with::<Painter>((key, part, at, editor.marks.clone()), format)
        .size(ink.size)
        .font(ink.font)
        .line_height(ink.line_height)
        .padding(0)
        .style(move |theme, status| {
            let mut look = iced::widget::text_editor::default(theme, status);
            look.background = Background::Color(Color::TRANSPARENT);
            look.border = Border::default();
            look.value = ink.color;
            look.selection = BLUE.scale_alpha(0.4);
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
                    .padding([2, 10])
                    .style(panel(BG, BG, 0.0)),
            )
            .padding(Padding::ZERO.left(3))
            .style(panel(VIOLET.scale_alpha(0.7), Color::TRANSPARENT, 2.0))
            .into()
        }
        Block::Code(language, code) => {
            let name = if language.is_empty() {
                "code"
            } else {
                language
            };
            let head = row![
                text(name).size(11).color(MUTED).width(Fill),
                copy_button(code)
            ]
            .align_y(iced::Center);
            let ink = Ink {
                size: 12.0,
                color: mix(VIOLET, TEXT, 0.6),
                font: Font::MONOSPACE,
                line_height: 1.3,
            };
            container(column![
                container(head).padding([2, 8]),
                rule::horizontal(1).style(line),
                container(selectable(key, at, 0, &part.editors[0], ink)).padding(10),
            ])
            .width(Fill)
            .padding(1)
            .style(panel(BG, LINE, 8.0))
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
        texts.sync([(false, source)].into_iter());
        let key = key(false, source);
        texts.perform(key, 0, 0, Action::SelectAll);
        texts.perform(key, 0, 0, Action::Edit(Edit::Delete));
        let editor = &texts.0[&key][0].editors[0];
        assert_eq!(editor.content.selection().as_deref(), Some("Plan"));
        assert_eq!(editor.content.text(), "Plan");
        // The cells of the table are editors of their own.
        texts.perform(key, 1, 3, Action::Select(Motion::DocumentEnd));
        let cell = &texts.0[&key][1].editors[3];
        assert_eq!(cell.content.selection().as_deref(), Some("2"));
        // A sync keeps the selection; plain words are not read as markdown.
        texts.sync([(false, source), (true, "**x**")].into_iter());
        assert!(texts.0[&key][0].editors[0].content.selection().is_some());
        let plain = &texts.0[&super::key(true, "**x**")][0].editors[0];
        assert_eq!(plain.content.text(), "**x**");
    }

    /// What Quote takes: the words selected in a message, and only the newest
    /// selection, since an older one is no longer drawn.
    #[test]
    fn only_the_newest_selection_is_taken() {
        let mut texts = Texts::default();
        let (one, two) = ("First reply", "Second reply");
        texts.sync([(false, one), (true, two)].into_iter());
        assert_eq!(texts.selected(false, one), None);
        texts.perform(key(false, one), 0, 0, Action::SelectAll);
        assert_eq!(texts.selected(false, one).as_deref(), Some("First reply"));
        texts.perform(key(true, two), 0, 0, Action::SelectAll);
        assert_eq!(texts.selected(false, one), None, "the old one ended");
        assert_eq!(texts.selected(true, two).as_deref(), Some("Second reply"));
        texts.deselect();
        assert_eq!(texts.selected(true, two), None);
    }
}
