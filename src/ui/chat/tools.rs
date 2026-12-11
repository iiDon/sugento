//! The steps agents take: which of a finished turn's rows fold away, a run of
//! steps as one block, and the row that stands for a folded turn.

use iced::widget::{Column, button, column, container, row, rule, text};
use iced::{Center, Fill, Font, Padding};

use super::row::{Block, Kind, Party, Row};
use crate::chatlog;
use crate::icons::{Icon, icon};
use crate::stream::State;
use crate::style::{BG, BLUE, GREEN, LINE, MUTED, ORANGE, TEXT, bold, ghost, line, panel};
use crate::ui::{El, spinner, step_icon};
use crate::{App, Message};

/// A run shows this many steps; earlier ones are only counted.
const SHOWN: usize = 8;

/// For each row, the fold it is hidden in, named by the fold's first row.
///
/// Once a turn is over, only its last answer stays, with whatever the user may
/// need: replies that asked the app to do something, questions, mail and the
/// app's notes. Rows from `running_since` on belong to the turn that runs now
/// and never fold.
pub fn folds(rows: &[Row], running_since: Option<u64>) -> Vec<Option<usize>> {
    let own = |row: &Row| row.kind == Kind::Message && row.sender != Party::User;
    let said = |row: &Row| row.blocks.iter().any(|b| matches!(b, Block::Text(_)));
    let asked = |row: &Row| row.blocks.iter().any(|b| matches!(b, Block::Status(_)));
    let mut folds = vec![None; rows.len()];
    let mut from = 0;
    for turn in rows.chunk_by(|a, b| a.turn == b.turn) {
        let over = turn
            .iter()
            .all(|row| running_since.is_none_or(|since| row.at < since));
        let answer = turn.iter().rposition(|row| own(row) && said(row));
        if let Some(answer) = answer.filter(|_| over) {
            let mut first = None;
            for (at, row) in turn[..answer].iter().enumerate() {
                if row.kind == Kind::Tool || (own(row) && !asked(row)) {
                    folds[from + at] = Some(*first.get_or_insert(from + at));
                }
            }
        }
        from += turn.len();
    }
    folds
}

/// A step in words: "Reading main.rs".
fn step<'a>(row: &Row<'a>) -> &'a str {
    row.blocks
        .iter()
        .find_map(|block| match block {
            Block::ToolCall(words) => Some(*words),
            _ => None,
        })
        .unwrap_or_default()
}

fn result<'a>(row: &Row<'a>) -> Option<&'a str> {
    row.blocks.iter().find_map(|block| match block {
        Block::ToolResult(words) if !words.is_empty() => Some(*words),
        _ => None,
    })
}

/// A run of steps as one line, and how many of them failed.
fn title(rows: &[Row], running: bool) -> String {
    let mut title = match rows {
        [one] if running => step(one).to_owned(),
        [one] => chatlog::plain(step(one), one.state == State::Failed),
        _ => chatlog::summary(rows.iter().map(step)),
    };
    let failed = rows.iter().filter(|r| r.state == State::Failed).count();
    if failed > 0 && rows.len() > 1 {
        title = format!("{title}  ·  {failed} failed");
    }
    title
}

fn arrow<'a>(open: bool) -> El<'a> {
    let which = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    icon(which, 13.0, MUTED)
}

/// One line of words that is cut where it does not fit.
fn clipped<'a>(words: &'a str, size: f32, font: Font, color: iced::Color) -> El<'a> {
    container(
        text(words)
            .size(size)
            .font(font)
            .color(color)
            .wrapping(text::Wrapping::None)
            .shaping(text::Shaping::Advanced),
    )
    .width(Fill)
    .clip(true)
    .into()
}

/// The steps an agent took in a row. `running` is set when the turn is at them
/// now.
pub fn steps<'a>(
    app: &App,
    rows: &[Row<'a>],
    running: bool,
    open: bool,
    toggle: Message,
) -> El<'a> {
    // Steps of the running turn stay open, so results are seen as they come.
    let unfolded = open || running || rows.iter().any(|row| row.call.is_some());
    let lead: El<'a> = if running {
        spinner(app, BLUE)
    } else if rows.iter().any(|row| row.state == State::Failed) {
        icon(Icon::Close, 13.0, ORANGE)
    } else {
        icon(Icon::CheckCircle, 13.0, GREEN.scale_alpha(0.8))
    };
    let head = button(
        row![
            lead,
            container(
                text(title(rows, running))
                    .size(12)
                    .font(bold())
                    .color(if running { TEXT } else { MUTED })
                    .shaping(text::Shaping::Advanced),
            )
            .width(Fill),
            arrow(unfolded),
        ]
        .spacing(8)
        .align_y(Center),
    )
    .width(Fill)
    .padding([7, 10])
    .style(ghost(false))
    .on_press(toggle);
    let mut all = column![head];
    if unfolded {
        let hidden = rows.len().saturating_sub(SHOWN);
        let mut list = Column::new().spacing(7);
        if hidden > 0 {
            list = list.push(
                text(format!("{hidden} earlier steps"))
                    .size(11)
                    .color(MUTED.scale_alpha(0.7)),
            );
        }
        for (at, said) in rows.iter().enumerate().skip(hidden) {
            // A turn with no live calls is at its last step.
            let active = match said.call {
                Some(_) => said.state == State::Running,
                None => running && at + 1 == rows.len(),
            };
            let failed = said.state == State::Failed;
            let lead: El<'a> = if active {
                spinner(app, BLUE)
            } else if failed {
                icon(Icon::Close, 13.0, ORANGE)
            } else if said.call.is_some() {
                icon(Icon::CheckCircle, 13.0, GREEN)
            } else {
                icon(step_icon(step(said)), 13.0, MUTED)
            };
            let words = if active {
                step(said).to_owned()
            } else {
                chatlog::plain(step(said), failed)
            };
            list = list.push(
                row![
                    lead,
                    text(words)
                        .size(12)
                        .font(Font::MONOSPACE)
                        .color(if active { TEXT } else { MUTED })
                        .shaping(text::Shaping::Advanced)
                ]
                .spacing(9)
                .align_y(Center),
            );
            // What the tool gave back, as one short line under the step.
            if let Some(preview) = result(said) {
                let tint = if failed {
                    ORANGE
                } else {
                    MUTED.scale_alpha(0.7)
                };
                list = list.push(
                    container(clipped(preview, 11.0, Font::MONOSPACE, tint))
                        .padding(Padding::ZERO.left(22)),
                );
            }
        }
        all = all
            .push(rule::horizontal(1).style(line))
            .push(container(list).padding([9, 12]));
    }
    container(all)
        .width(Fill)
        .padding(1)
        .clip(true)
        .style(panel(BG, LINE, 10.0))
        .into()
}

/// How many steps a folded turn hides and what they did.
fn label(hidden: &[&Row]) -> String {
    let count = hidden.len();
    let noun = if count == 1 { "step" } else { "steps" };
    let tools = hidden.iter().filter(|row| row.kind == Kind::Tool);
    let done = chatlog::summary(tools.map(|row| step(row)));
    if done.is_empty() {
        format!("{count} {noun}")
    } else {
        format!("{count} {noun}  ·  {done}")
    }
}

/// The hidden part of a finished turn, as one row that opens it.
pub fn fold<'a>(hidden: &[&Row], open: bool, toggle: Message) -> El<'a> {
    button(
        row![
            icon(Icon::CheckCircle, 13.0, GREEN.scale_alpha(0.8)),
            container(
                text(label(hidden))
                    .size(12)
                    .color(MUTED)
                    .wrapping(text::Wrapping::None)
            )
            .width(Fill)
            .clip(true),
            arrow(open),
        ]
        .spacing(8)
        .align_y(Center),
    )
    .width(Fill)
    .padding([7, 10])
    .style(ghost(true))
    .on_press(toggle)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Agent, ModelSpec, Role, Who};
    use crate::question::{Answer, Question};
    use crate::ui::chat::row::rows;

    fn agent() -> Agent {
        let spec = ModelSpec::parse("claude:haiku").unwrap();
        Agent::new(1, "chief".into(), Role::Chief, spec, Default::default())
    }

    #[test]
    fn a_finished_turn_folds_to_its_answer() {
        let mut agent = agent();
        agent.push(Who::User, "do it");
        agent.push(Who::Agent, "I will look.");
        agent.push(Who::Tool, "Reading a");
        agent.push(Who::Agent, "I told the lead.");
        agent.transcript[3].chips = vec!["told lead:web".into()];
        agent.push(Who::System, "A note.");
        agent.push(Who::Agent, "Done.");
        agent.push(Who::User, "again");
        agent.push(Who::Tool, "Reading a");
        agent.push(Who::Agent, "Still done.");
        for entry in &mut agent.transcript[6..] {
            entry.at += 5;
        }
        let since = agent.transcript[6].at;
        let rows = rows(&agent, 0);
        let one = Some(1);
        assert_eq!(
            folds(&rows, None),
            [None, one, one, None, None, None, None, Some(7), None]
        );
        // The turn that runs now stays open.
        assert_eq!(
            folds(&rows, Some(since)),
            [None, one, one, None, None, None, None, None, None]
        );
    }

    #[test]
    fn a_question_never_folds_and_is_not_the_answer() {
        let mut agent = agent();
        agent.push(Who::User, "do it");
        agent.push(Who::Tool, "Reading a");
        for words in ["May I?", "Done.", "Which one?"] {
            agent.push(Who::Agent, words);
        }
        for at in [2, 4] {
            agent.transcript[at].question = Some(Question {
                id: at as u64,
                options: Vec::new(),
                answer: Answer::Pending,
            });
        }
        assert_eq!(
            folds(&rows(&agent, 0), None),
            [None, Some(1), None, None, None]
        );
    }

    #[test]
    fn titles_say_what_was_done_and_what_failed() {
        let mut agent = agent();
        agent.push(Who::Tool, "Reading a");
        agent.push(Who::Tool, "Running cargo test");
        let mut steps = rows(&agent, 0);
        assert_eq!(title(&steps, false), "Read 1 file and ran 1 command");
        steps[1].state = State::Failed;
        assert_eq!(
            title(&steps, false),
            "Read 1 file and ran 1 command  ·  1 failed"
        );
        assert_eq!(title(&steps[1..], false), "Tried to run cargo test");
        assert_eq!(title(&steps[..1], true), "Reading a");
        let hidden: Vec<&Row> = steps.iter().collect();
        assert_eq!(label(&hidden), "2 steps  ·  Read 1 file and ran 1 command");
    }
}
