//! The rows on screen, drawn with the widgets of the old chat.

use iced::widget::{Column, Space, button, column, row, scrollable, sensor, text};
use iced::{Center, Fill, Size};

use super::row::{Kind, Row, live_text, rows as rows_of};
use super::window::{self, Key, View};
use crate::chatlog;
use crate::icons::{Icon, icon};
use crate::model::{Agent, Entry, Role, Who};
use crate::status::State as Status;
use crate::style::{BLUE, GREEN, MUTED, VIOLET};
use crate::ui::{
    CHAT_SHOWN, El, PAD, byline, ghost, labeled, message_view, offset, question_card, rich,
    status_color, steps, turn_fold, typing, update_card,
};
use crate::{App, Message};

/// The room between two things in the chat.
const GAP: f32 = 14.0;

/// The lines above the messages (the help of an empty chat) and under them:
/// the words being written, what the agent is doing and how to retry. The old
/// view shows them too.
pub fn extras<'a>(
    app: &'a App,
    agent: &'a Agent,
    status: &Status,
    speaker: &str,
    help: Option<&'a str>,
) -> (Option<El<'a>>, Vec<El<'a>>) {
    let above = help.map(|help| {
        column![
            icon(Icon::Chat, 22.0, VIOLET),
            text(help).size(13).color(MUTED)
        ]
        .spacing(12)
        .into()
    });
    let mut below: Vec<El<'a>> = Vec::new();
    let live = live_text(agent);
    if agent.busy {
        if !live.is_empty() {
            below.push(
                column![byline(Icon::Cpu, speaker.to_owned(), GREEN), rich(live)]
                    .spacing(6)
                    .into(),
            );
        }
        let doing = if !live.is_empty() {
            "Writing".to_owned()
        } else if agent.activity.is_empty() {
            "Thinking".to_owned()
        } else {
            agent.activity.clone()
        };
        below.push(
            row![typing(app, BLUE), text(doing).size(12).color(BLUE)]
                .spacing(9)
                .align_y(Center)
                .into(),
        );
    } else if matches!(agent.role, Role::Worker { .. })
        && agent.ready
        && !agent.inbox.is_empty()
        && crate::resume::may_start(agent)
    {
        below.push(
            row![
                icon(Icon::Clock, 13.0, MUTED),
                text("Waiting for a free worker slot").size(12).color(MUTED)
            ]
            .spacing(8)
            .align_y(Center)
            .into(),
        );
    }
    if matches!(
        status,
        Status::Failed(_)
            | Status::StoppedEarly(_)
            | Status::StoppedByUser
            | Status::Paused { .. }
            | Status::Closed
    ) {
        below.push(
            column![
                text(status.text(offset()))
                    .size(12)
                    .color(status_color(status)),
                button(labeled(Icon::Refresh, "Retry", BLUE))
                    .padding([6, 10])
                    .style(ghost(true))
                    .on_press(Message::Retry(agent.id)),
            ]
            .spacing(8)
            .into(),
        );
    }
    (above, below)
}

/// One thing in the list. The numbers are places in the shown entries.
#[derive(Debug, PartialEq)]
enum Item {
    /// The row that hides the steps of the turn that starts folding here.
    Fold(usize),
    /// A run of steps, up to but not with `to`.
    Steps {
        from: usize,
        to: usize,
    },
    Entry(usize),
}

/// What is listed: steps in a row are one item, and a folded turn hides its
/// entries behind one.
fn items(rows: &[Row], folds: &[Option<usize>], open: impl Fn(usize) -> bool) -> Vec<Item> {
    let mut items = Vec::new();
    let mut index = 0;
    while index < folds.len() {
        if let Some(first) = folds[index] {
            if first == index {
                items.push(Item::Fold(first));
            }
            if !open(first) {
                index += 1;
                continue;
            }
        }
        if rows[index].kind == Kind::Tool {
            let from = index;
            while index < folds.len()
                && rows[index].kind == Kind::Tool
                && folds[index] == folds[from]
            {
                index += 1;
            }
            items.push(Item::Steps { from, to: index });
        } else {
            items.push(Item::Entry(index));
            index += 1;
        }
    }
    items
}

/// A guess at the height of a message that was never built.
fn guess(entry: &Entry) -> f32 {
    let lines: usize = chatlog::cut(&entry.text)
        .unwrap_or(&entry.text)
        .lines()
        .map(|line| line.len() / 55 + 1)
        .sum();
    let around = match entry.who {
        Who::User => 20.0,
        _ => 40.0,
    };
    around + 19.0 * lines as f32
}

/// The chat as a scrolling list that builds only the rows near the screen.
pub fn log<'a>(
    app: &'a App,
    view: &View,
    agent: &'a Agent,
    speaker: &str,
    above: Option<El<'a>>,
    below: Vec<El<'a>>,
) -> El<'a> {
    let skip = agent.transcript.len().saturating_sub(CHAT_SHOWN);
    let entries = &agent.transcript[skip..];
    // The words being written are under the list, with the other live lines.
    let mut rows = rows_of(agent, skip);
    rows.truncate(entries.len());
    let folds = chatlog::folds(entries, agent.busy.then_some(agent.turn_started));
    // What the user unfolded is remembered by entry id.
    let key_of = |at: usize| entries[at].id as usize;
    let opened = |key: usize| app.steps_open.contains(&(agent.id, key));
    let items = items(&rows, &folds, |first| opened(key_of(first) | chatlog::TURN));

    let keys: Vec<Key> = items
        .iter()
        .map(|item| match *item {
            Item::Fold(first) => Key::Fold(entries[first].id),
            Item::Steps { from, .. } => Key::Steps(entries[from].id),
            Item::Entry(at) => Key::Entry(entries[at].id),
        })
        .collect();
    let heights: Vec<f32> = items
        .iter()
        .zip(&keys)
        .map(|(item, &key)| {
            view.height_of(agent.id, key).unwrap_or(match *item {
                Item::Fold(_) | Item::Steps { .. } => 34.0,
                Item::Entry(at) => guess(&entries[at]),
            })
        })
        .collect();
    // What is under the messages scrolls too.
    let under = match view.height_of(agent.id, Key::Below) {
        Some(height) if !below.is_empty() => height + GAP + PAD,
        _ => PAD,
    };
    let shown = window::visible(&heights, GAP, view.from_end - under, view.height);

    let calls = if agent.busy { &agent.rows[..] } else { &[] };
    let build = |at: usize| -> El<'a> {
        match items[at] {
            Item::Fold(first) => {
                let hidden: Vec<&'a Entry> = entries
                    .iter()
                    .zip(&folds)
                    .filter(|(_, fold)| **fold == Some(first))
                    .map(|(entry, _)| entry)
                    .collect();
                let key = key_of(first) | chatlog::TURN;
                turn_fold(&hidden, opened(key), Message::ToggleSteps(agent.id, key))
            }
            Item::Steps { from, to } => {
                // The last calls belong to the last steps.
                let after = rows[to..].iter().filter(|r| r.kind == Kind::Tool).count();
                let running = agent.busy && to == entries.len() && live_text(agent).is_empty();
                let key = key_of(from);
                steps(
                    app,
                    &entries[from..to],
                    &calls[..calls.len().saturating_sub(after)],
                    running,
                    opened(key),
                    Message::ToggleSteps(agent.id, key),
                )
            }
            Item::Entry(at) => {
                let entry = &entries[at];
                let key = key_of(at) | chatlog::MORE;
                let toggle = Message::ToggleSteps(agent.id, key);
                match (&entry.question, &entry.report) {
                    (Some(asked), _) => question_card(&app.texts, agent.id, entry, asked, speaker),
                    (None, Some(report)) => {
                        update_card::view(entry, report, speaker, opened(key), toggle)
                    }
                    (None, None) => message_view(&app.texts, entry, speaker, opened(key), toggle),
                }
            }
        }
    };
    let id = agent.id;
    let measured = |key: Key, content: El<'a>| -> El<'a> {
        let report = move |size: Size| Message::ChatMeasured(id, key, size.height);
        sensor(content)
            .key((id, key))
            .anticipate(window::OVER)
            .on_show(report)
            .on_resize(report)
            .into()
    };

    // One child for each thing, built or not, so that every widget keeps its
    // place, as in the old view. (iced's keyed column mixes up the states of
    // its widgets when rows leave one end and join the other.)
    let rows = (0..items.len()).map(|at| {
        if shown.contains(&at) {
            measured(keys[at], build(at))
        } else {
            Space::new().height(heights[at]).into()
        }
    });
    let mut list = Column::new()
        .spacing(GAP)
        .padding(PAD)
        .extend(above)
        .extend(rows)
        .width(Fill);
    if !below.is_empty() {
        let below = Column::with_children(below).spacing(GAP).width(Fill);
        list = list.push(measured(Key::Below, below.into()));
    }
    scrollable(list)
        .on_scroll(|at| Message::ChatScrolled(at.absolute_offset().y, at.bounds().height))
        .height(Fill)
        .width(Fill)
        .anchor_bottom()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelSpec;

    #[test]
    fn steps_are_one_item_and_a_folded_turn_hides_its_entries() {
        let spec = ModelSpec::parse("claude:haiku").unwrap();
        let mut agent = Agent::new(1, "chief".into(), Role::Chief, spec, Default::default());
        agent.push(Who::User, "do it");
        agent.push(Who::Tool, "Reading a");
        agent.push(Who::Tool, "Reading b");
        agent.push(Who::Agent, "Done.");
        let rows = rows_of(&agent, 0);
        let folds = chatlog::folds(&agent.transcript, None);
        assert_eq!(
            items(&rows, &folds, |_| false),
            [Item::Entry(0), Item::Fold(1), Item::Entry(3)]
        );
        assert_eq!(
            items(&rows, &folds, |_| true),
            [
                Item::Entry(0),
                Item::Fold(1),
                Item::Steps { from: 1, to: 3 },
                Item::Entry(3)
            ]
        );
    }
}
