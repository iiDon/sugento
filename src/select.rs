//! Chat text that can be selected with the mouse and copied with Ctrl+C.
//!
//! iced's plain text has no selection, so each message is shown by read-only
//! text editors. This module cuts a message into blocks, keeps the editors'
//! contents between frames and paints bold and code inside them.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

use iced::widget::text_editor::{Action, Content};

use crate::chatlog;
use crate::model::{Entry, Who};
use crate::table::{self, Align};

/// How a message's source is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// As typed, such as the user's own message.
    Plain,
    /// With headings, lists, bold and code.
    Markdown,
    /// An app note: only bold and code.
    Note,
}

/// What looks different inside a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Bold,
    Code,
    Bullet,
}

/// The marked parts of every line of a block.
pub type Marks = Arc<Vec<Vec<(Range<usize>, Mark)>>>;

#[derive(Debug, PartialEq)]
pub enum Block {
    Heading(String),
    /// Lines of running text, selectable as one piece.
    Text(String, Marks),
    /// A fenced code block, without the fences.
    Code(String),
    /// A table, row by row; the first row is the header. Each cell is
    /// selectable by itself.
    Table(Vec<Align>, Vec<Vec<Cell>>),
}

/// The words of one table cell and their marks.
pub type Cell = (String, Marks);

/// Names a cell of the table that is block `part`, where a block is named.
pub fn cell_id(part: usize, cell: usize) -> usize {
    ((cell + 1) << 16) | part
}

pub fn blocks(kind: Kind, source: &str) -> Vec<Block> {
    match kind {
        Kind::Plain => vec![Block::Text(source.to_owned(), Marks::default())],
        Kind::Note => {
            let (lines, marks): (Vec<_>, Vec<_>) = source.lines().map(inline).unzip();
            vec![Block::Text(lines.join("\n"), Arc::new(marks))]
        }
        Kind::Markdown => markdown(source),
    }
}

fn markdown(source: &str) -> Vec<Block> {
    type Line = (String, Vec<(Range<usize>, Mark)>);
    fn close(lines: &mut Vec<Line>, blocks: &mut Vec<Block>) {
        while lines.last().is_some_and(|(line, _)| line.is_empty()) {
            lines.pop();
        }
        if !lines.is_empty() {
            let (words, marks): (Vec<_>, Vec<_>) = lines.drain(..).unzip();
            blocks.push(Block::Text(words.join("\n"), Arc::new(marks)));
        }
    }
    let mut blocks = Vec::new();
    let mut lines: Vec<Line> = Vec::new();
    let mut code: Option<Vec<&str>> = None;
    let source: Vec<&str> = source.lines().collect();
    let mut next = 0;
    while let Some(&line) = source.get(next) {
        next += 1;
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            match code.take() {
                Some(code) => blocks.push(Block::Code(code.join("\n"))),
                None => {
                    close(&mut lines, &mut blocks);
                    code = Some(Vec::new());
                }
            }
        } else if let Some(code) = &mut code {
            code.push(line);
        } else if let Some((table, taken)) = table::parse(&source[next - 1..]) {
            close(&mut lines, &mut blocks);
            let cell = |words: &String| {
                let (words, marks) = inline(words);
                (words, Arc::new(vec![marks]))
            };
            let rows = std::iter::once(&table.header).chain(&table.rows);
            blocks.push(Block::Table(
                table.align,
                rows.map(|row| row.iter().map(cell).collect()).collect(),
            ));
            next += taken - 1;
        } else if trimmed.is_empty() {
            // One empty line between paragraphs, none at the start.
            if lines.last().is_some_and(|(line, _)| !line.is_empty()) {
                lines.push((String::new(), Vec::new()));
            }
        } else if trimmed.starts_with('#') {
            close(&mut lines, &mut blocks);
            let title = trimmed.trim_start_matches('#').trim().replace("**", "");
            blocks.push(Block::Heading(title));
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            const BULLET: &str = "•  ";
            let (words, marks) = inline(rest);
            let mut all = vec![(0..BULLET.len(), Mark::Bullet)];
            all.extend(
                marks
                    .into_iter()
                    .map(|(at, mark)| (at.start + BULLET.len()..at.end + BULLET.len(), mark)),
            );
            lines.push((format!("{BULLET}{words}"), all));
        } else {
            lines.push(inline(trimmed));
        }
    }
    close(&mut lines, &mut blocks);
    if let Some(code) = code {
        blocks.push(Block::Code(code.join("\n")));
    }
    blocks
}

/// A line without its `**` and backticks, and where they were.
fn inline(source: &str) -> (String, Vec<(Range<usize>, Mark)>) {
    let mut words = String::new();
    let mut marks = Vec::new();
    for (index, part) in source.split("**").enumerate() {
        for (inner, piece) in part.split('`').enumerate() {
            let from = words.len();
            words.push_str(piece);
            let mark = if inner % 2 == 1 {
                Mark::Code
            } else if index % 2 == 1 {
                Mark::Bold
            } else {
                continue;
            };
            if !piece.is_empty() {
                marks.push((from..words.len(), mark));
            }
        }
    }
    (words, marks)
}

/// One block of a message with the editor content that holds its selection.
pub struct Part {
    pub block: Block,
    pub content: Content,
    /// The contents of a table's cells, row by row.
    pub cells: Vec<Content>,
}

/// The editor contents of the messages in the open chat.
#[derive(Default)]
pub struct Texts(HashMap<u64, Vec<Part>>);

fn parts(kind: Kind, source: &str) -> Vec<Part> {
    blocks(kind, source)
        .into_iter()
        .map(|block| {
            let mut cells = Vec::new();
            let content = match &block {
                Block::Heading(words) | Block::Text(words, _) | Block::Code(words) => {
                    Content::with_text(words)
                }
                Block::Table(_, rows) => {
                    cells = rows
                        .iter()
                        .flatten()
                        .map(|(words, _)| Content::with_text(words))
                        .collect();
                    Content::new()
                }
            };
            Part {
                block,
                content,
                cells,
            }
        })
        .collect()
}

/// A message is known by its words, so that its selection stays while the
/// chat grows.
pub fn key(kind: Kind, source: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    (kind, source).hash(&mut hasher);
    hasher.finish()
}

/// How the words of a message are read.
pub fn kind(entry: &Entry) -> Kind {
    match entry.who {
        _ if entry.question.is_some() => Kind::Markdown,
        Who::User => Kind::Plain,
        Who::System => Kind::Note,
        _ => Kind::Markdown,
    }
}

impl Texts {
    pub fn get(&self, key: u64) -> Option<&[Part]> {
        self.0.get(&key).map(Vec::as_slice)
    }

    /// Makes contents for new messages and drops those no longer shown.
    pub fn sync(&mut self, entries: &[Entry]) {
        let mut kept = HashMap::new();
        for entry in entries.iter().filter(|e| e.who != Who::Tool) {
            let kind = kind(entry);
            let all = chatlog::copy_text(entry);
            // A long reply is also shown cut, until it is opened.
            for source in [Some(all), chatlog::cut(all)].into_iter().flatten() {
                let key = key(kind, source);
                kept.entry(key).or_insert_with(|| {
                    // Keep the old content, and with it the selection.
                    self.0.remove(&key).unwrap_or_else(|| parts(kind, source))
                });
            }
        }
        self.0 = kept;
    }

    /// Moves the cursor or the selection. Edits are ignored: the text is
    /// there to be read.
    pub fn perform(&mut self, key: u64, part: usize, action: Action) {
        if action.is_edit() {
            return;
        }
        let (cell, part) = (part >> 16, part & 0xffff);
        let content = self
            .0
            .get_mut(&key)
            .and_then(|parts| parts.get_mut(part))
            .and_then(|part| match cell.checked_sub(1) {
                Some(cell) => part.cells.get_mut(cell),
                None => Some(&mut part.content),
            });
        if let Some(content) = content {
            content.perform(action);
        }
    }
}

/// Hands an editor the marks of its block, line by line.
pub struct Painter {
    marks: Marks,
    line: usize,
}

impl iced::advanced::text::Highlighter for Painter {
    /// The message and block first: a widget that is reused for other words
    /// then paints them anew.
    type Settings = (u64, usize, Marks);
    type Highlight = Mark;
    type Iterator<'a> = std::vec::IntoIter<(Range<usize>, Mark)>;

    fn new(settings: &Self::Settings) -> Self {
        Self {
            marks: settings.2.clone(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_block_copies_only_its_code() {
        let reply = "Run this:\n```sh\n  cargo test\ncargo build\n```\nThen stop.";
        let code: Vec<_> = blocks(Kind::Markdown, reply)
            .into_iter()
            .filter_map(|block| match block {
                Block::Code(code) => Some(code),
                _ => None,
            })
            .collect();
        assert_eq!(code, ["  cargo test\ncargo build"]);
    }

    #[test]
    fn a_table_is_a_block_of_its_own_but_not_inside_code() {
        let reply = "Look:\n| a | **b** |\n|---|---|\n| 1 | 2 |\n```\n| c |\n|---|\n```";
        let shown = blocks(Kind::Markdown, reply);
        let [Block::Text(..), Block::Table(_, rows), Block::Code(code)] = shown.as_slice() else {
            panic!("text, table and code: {shown:?}");
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][1].0, "b");
        assert_eq!(rows[0][1].1[0], [(0..1, Mark::Bold)]);
        assert_eq!(code, "| c |\n|---|");
    }

    #[test]
    fn markdown_reads_as_words_with_marks() {
        let shown = blocks(Kind::Markdown, "## **Plan**\n\nA **b** `c`\n\n\n- d\n");
        let [Block::Heading(title), Block::Text(words, marks)] = shown.as_slice() else {
            panic!("a heading and one text: {shown:?}");
        };
        assert_eq!(title, "Plan");
        assert_eq!(words, "A b c\n\n•  d");
        assert_eq!(marks[0], [(2..3, Mark::Bold), (4..5, Mark::Code)]);
        assert_eq!(marks[2], [(0.."•  ".len(), Mark::Bullet)]);
    }
}
