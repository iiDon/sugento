//! Markdown tables in the chat: which lines are one, and how wide its
//! columns are.

/// Where a column's words sit, from the `:---:` marks under the header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// A table read from markdown. Every row, the header too, has as many cells
/// as `align` has entries.
#[derive(Debug, PartialEq)]
pub struct Table {
    pub align: Vec<Align>,
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// The table that starts at the first of `lines` and how many lines it takes;
/// `None` when they do not start with one. A table is a header line, a line
/// of dashes with as many cells, and the lines with a `|` that follow.
pub fn parse(lines: &[&str]) -> Option<(Table, usize)> {
    let [header, dashes, rest @ ..] = lines else {
        return None;
    };
    let header = cells(header)?;
    let mut align: Vec<Align> = cells(dashes)?
        .iter()
        .map(|cell| alignment(cell))
        .collect::<Option<_>>()?;
    if align.len() != header.len() {
        return None;
    }
    let mut rows: Vec<Vec<String>> = rest
        .iter()
        .take_while(|line| !line.trim_start().starts_with("```"))
        .map_while(|line| cells(line))
        .collect();
    let taken = 2 + rows.len();
    // A longer row widens the table, so that none of its words are lost.
    let width = rows.iter().map(Vec::len).fold(header.len(), usize::max);
    align.resize(width, Align::Left);
    let mut header = header;
    header.resize(width, String::new());
    for row in &mut rows {
        row.resize(width, String::new());
    }
    Some((
        Table {
            align,
            header,
            rows,
        },
        taken,
    ))
}

/// The cells of one line; `None` when it has no `|`. `\|` is a pipe inside a
/// cell.
fn cells(line: &str) -> Option<Vec<String>> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut letters = line.trim().chars().peekable();
    while let Some(letter) = letters.next() {
        match letter {
            '\\' if letters.peek() == Some(&'|') => cell.extend(letters.next()),
            '|' => cells.push(std::mem::take(&mut cell).trim().to_owned()),
            _ => cell.push(letter),
        }
    }
    if cells.is_empty() {
        return None;
    }
    // The outer pipes are optional.
    if !cell.trim().is_empty() {
        cells.push(cell.trim().to_owned());
    }
    if line.trim_start().starts_with('|') {
        cells.remove(0);
    }
    (!cells.is_empty()).then_some(cells)
}

fn alignment(cell: &str) -> Option<Align> {
    let (left, rest) = match cell.strip_prefix(':') {
        Some(rest) => (true, rest),
        None => (false, cell),
    };
    let (right, dashes) = match rest.strip_suffix(':') {
        Some(dashes) => (true, dashes),
        None => (false, rest),
    };
    if dashes.is_empty() || dashes.bytes().any(|b| b != b'-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => Align::Center,
        (false, true) => Align::Right,
        _ => Align::Left,
    })
}

/// No column is squeezed below this, unless its words are narrower...
const NARROW: f32 = 90.0;
/// ...and in a table that has to scroll, none is wider than this.
const SCROLLED: f32 = 180.0;

/// Column widths for a table whose cells would like `natural` widths, with
/// `room` for all of them: as they are when they fit, else the wide ones are
/// squeezed so that their words wrap. When even that is too wide, the caller
/// scrolls sideways.
pub fn fit(natural: &[f32], room: f32) -> Vec<f32> {
    let wanted: f32 = natural.iter().sum();
    if wanted <= room {
        return natural.to_vec();
    }
    let least: f32 = natural.iter().map(|w| w.min(NARROW)).sum();
    if least > room {
        return natural.iter().map(|w| w.min(SCROLLED)).collect();
    }
    let share = (room - least) / (wanted - least);
    natural
        .iter()
        .map(|w| w.min(NARROW) + (w - w.min(NARROW)) * share)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Option<(Table, usize)> {
        parse(&text.lines().collect::<Vec<_>>())
    }

    #[test]
    fn a_table_has_a_header_rows_and_alignment() {
        let (table, taken) = read("| A | B | C |\n|:--|:-:|--:|\n| 1 | ✅ | 3 |\n\nafter").unwrap();
        assert_eq!(taken, 3);
        assert_eq!(table.header, ["A", "B", "C"]);
        assert_eq!(table.rows, [["1", "✅", "3"]]);
        assert_eq!(table.align, [Align::Left, Align::Center, Align::Right]);
    }

    #[test]
    fn the_outer_pipes_are_optional_and_a_cell_may_be_empty() {
        let (table, _) = read("| | Now |\n|---|---|\n| Speed | slow |").unwrap();
        assert_eq!(table.header, ["", "Now"]);
        let (table, taken) = read("A | B\n--- | ---\n1 | 2\nplain words").unwrap();
        assert_eq!(table.header, ["A", "B"]);
        assert_eq!(table.rows, [["1", "2"]]);
        assert_eq!(taken, 3);
    }

    #[test]
    fn an_escaped_pipe_stays_in_its_cell() {
        let (table, _) = read("| a \\| b | c |\n|---|---|\n| x\\|y | \\n |").unwrap();
        assert_eq!(table.header, ["a | b", "c"]);
        assert_eq!(table.rows, [["x|y", "\\n"]]);
    }

    #[test]
    fn uneven_rows_are_made_even() {
        let (table, _) = read("|A|B|\n|-|-|\n|1|\n|1|2|3|").unwrap();
        assert_eq!(table.header, ["A", "B", ""]);
        assert_eq!(table.rows, [["1", "", ""], ["1", "2", "3"]]);
        assert_eq!(table.align.len(), 3);
    }

    #[test]
    fn rows_stop_at_a_code_fence_and_taken_counts_them() {
        let (table, taken) = read("|A|\n|-|\n|1|\n```rust |x\n|2|").unwrap();
        assert_eq!(table.rows, [["1"]]);
        assert_eq!(taken, 3);
        let (table, taken) = read("|A|\n|-|\nplain").unwrap();
        assert!(table.rows.is_empty());
        assert_eq!(taken, 2);
    }

    #[test]
    fn the_first_part_of_a_folded_reply_is_still_a_table() {
        let long = format!("|A|\n|-|\n{}", "|x|\n".repeat(60));
        let (table, _) = read(crate::chatlog::cut(&long).unwrap()).unwrap();
        assert_eq!(table.rows.len(), 28);
    }

    #[test]
    fn other_lines_are_not_a_table() {
        assert_eq!(read("a | b\nc | d"), None);
        assert_eq!(read("a | b\n---"), None);
        assert_eq!(read("|a|b|\n|---|"), None);
        assert_eq!(read("words\n|---|"), None);
        assert_eq!(read("|a|\n|:|"), None);
    }

    #[test]
    fn columns_are_squeezed_before_the_table_scrolls() {
        assert_eq!(fit(&[40.0, 200.0], 300.0), [40.0, 200.0]);
        assert_eq!(fit(&[40.0, 290.0], 230.0), [40.0, 190.0]);
        assert_eq!(fit(&[260.0, 260.0], 100.0), [SCROLLED, SCROLLED]);
    }
}
