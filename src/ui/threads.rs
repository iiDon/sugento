//! The thread list of the orchestrator chat (issue #142): General first, then
//! the card threads, the ones that need the user before the rest.

use std::cmp::Reverse;
use std::collections::HashMap;

use crate::focus::button;
use iced::widget::text::Wrapping;
use iced::widget::{Column, Row, column, container, mouse_area, row, space, text, text_input};
use iced::{Center, Fill};

use super::{El, dot, status_color};
use crate::model::{Agent, Card, Project, Thread};
use crate::style::{
    CARD, LINE, MUTED, ORANGE, TEXT, alpha, bold, column_color, input, nav, panel, radius, sp,
    text_size,
};
use crate::{App, Message, palette, status, words};

/// One line of the list.
#[derive(Debug, PartialEq)]
pub struct Line {
    pub thread: Thread,
    pub title: String,
    pub needs_you: bool,
    pub unread: usize,
}

/// The threads of the chat. A card has one once it has talk, or while it
/// needs the user; a card that is over keeps its talk but leaves the list.
/// The open thread is on screen, so it has no unread messages.
pub fn lines(project: &Project, chief: &Agent, open: Thread) -> Vec<Line> {
    // One pass each over the chat, not one per thread.
    let unreads = chief.unreads(project);
    let count = |thread| {
        if thread == open {
            0
        } else {
            unreads.get(&thread).copied().unwrap_or(0)
        }
    };
    let mut newest: HashMap<Thread, u64> = HashMap::new();
    for e in &chief.transcript {
        newest.insert(e.thread, e.id);
    }
    let asked = asked(project, chief);
    let mut cards: Vec<(bool, u64, Line)> = project
        .cards
        .iter()
        .filter(|card| !card.is_over())
        .filter_map(|card| {
            let thread = Thread::Card(card.id);
            let talk = newest.get(&thread).copied();
            let needs_you = needs_you(project, card, asked);
            if talk.is_none() && !needs_you && open != thread {
                return None;
            }
            let line = Line {
                thread,
                title: card.title.clone(),
                needs_you,
                unread: count(thread),
            };
            Some((needs_you, talk.unwrap_or(0), line))
        })
        .collect();
    // Needs the user first, then the newest talk.
    cards.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    let general = Line {
        thread: Thread::General,
        title: words::THREAD_GENERAL.to_owned(),
        needs_you: asked == Some(Thread::General),
        unread: count(Thread::General),
    };
    std::iter::once(general)
        .chain(cards.into_iter().map(|(_, _, line)| line))
        .collect()
}

/// A question that waits for the user, in the thread it was asked in.
fn asked(project: &Project, chief: &Agent) -> Option<Thread> {
    crate::question::pending(chief).map(|(e, _)| project.home(e.thread))
}

fn needs_you(project: &Project, card: &Card, asked: Option<Thread>) -> bool {
    status::of_card(project, card).needs_you() || asked == Some(Thread::Card(card.id))
}

/// The line of one card's thread, whether it has talk yet or not: what the
/// card popup shows on its way into that thread.
pub fn card_line(project: &Project, chief: &Agent, card: &Card, open: bool) -> Line {
    let thread = Thread::Card(card.id);
    Line {
        thread,
        title: card.title.clone(),
        needs_you: needs_you(project, card, asked(project, chief)),
        unread: if open {
            0
        } else {
            chief.unread(project, thread)
        },
    }
}

/// "Needs you" and the unread count of a thread, as its chip shows them.
pub fn marks<'a>(line: &Line) -> Row<'a, Message> {
    let mut marks = Row::new().spacing(sp::S8).align_y(Center);
    if line.needs_you {
        marks = marks.push(
            text(words::NEEDS_YOU)
                .size(text_size::CAPTION)
                .color(ORANGE),
        );
    }
    if line.unread > 0 {
        marks = marks.push(
            container(
                text(line.unread.to_string())
                    .size(text_size::CAPTION)
                    .font(bold()),
            )
            .padding(sp::CHIP)
            .style(panel(
                ORANGE.scale_alpha(alpha::FILL),
                ORANGE.scale_alpha(alpha::STRONG),
                radius::ROUND,
            )),
        );
    }
    marks
}

pub fn view<'a>(app: &'a App, project: &'a Project, chief: &'a Agent) -> El<'a> {
    // The old chat view has no threads.
    if app.state.old_chat {
        return iced::widget::Space::new().into();
    }
    let mut list = Row::new().spacing(sp::S6);
    for line in lines(project, chief, app.open_thread()) {
        let tint = match line.thread {
            Thread::General => MUTED,
            Thread::Card(id) => project
                .cards
                .iter()
                .find(|c| c.id == id)
                .map_or(MUTED, |c| status_color(&status::of_card(project, c))),
        };
        let mut label = Row::new().spacing(sp::S8).align_y(Center).push(dot(tint));
        let title = text(super::cut_title(&line.title, 24).into_owned()).size(text_size::CAPTION);
        label = label.push(if line.needs_you {
            title.font(bold()).color(ORANGE)
        } else {
            title.color(TEXT)
        });
        if line.needs_you || line.unread > 0 {
            label = label.push(marks(&line));
        }
        list = list.push(
            button(row![label])
                .padding(sp::BUTTON_SM)
                .style(nav(line.thread == app.open_thread()))
                .on_press(Message::OpenThread(line.thread)),
        );
    }
    let mut all = iced::widget::Column::new()
        .spacing(sp::S6)
        .push(list.wrap());
    // "Move to card...": pick where the message goes.
    if let Some(pick) = &app.moving {
        all = all.push(picker(project, pick));
    }
    container(all).padding([sp::S8, sp::S14]).into()
}

/// The id of the picker's search box, to put the cursor in it.
pub const PICK_ID: &str = "move-to-card";

/// The "Move to card..." picker (#499): which message moves, and the search
/// over every open card.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Picker {
    /// The chat entry that moves.
    pub entry: u64,
    pub query: String,
    /// The picked result, as a place in [`choices`].
    pub picked: usize,
    /// The first result on screen.
    top: usize,
}

impl Picker {
    pub fn new(entry: u64) -> Self {
        Self {
            entry,
            ..Self::default()
        }
    }

    /// New words in the search box: the best match is picked again.
    pub fn search(&mut self, query: String) {
        self.query = query;
        self.picked = 0;
        self.top = 0;
    }

    /// Up (-1) or Down (1) among `count` results. The ends wrap around, as
    /// in the command palette.
    pub fn step(&mut self, by: i32, count: usize) {
        if count == 0 {
            return;
        }
        let at = self.picked.min(count - 1) as i64 + i64::from(by);
        self.picked = at.rem_euclid(count as i64) as usize;
        if self.picked < self.top {
            self.top = self.picked;
        } else if self.picked >= self.top + palette::ROWS {
            self.top = self.picked + 1 - palette::ROWS;
        }
    }

    /// The picked card among these results, if there is one.
    pub fn chosen<'a>(&self, found: &[&'a Card]) -> Option<&'a Card> {
        let last = found.len().checked_sub(1)?;
        found.get(self.picked.min(last)).copied()
    }
}

/// Every card a message can move to, best match for `query` first; with no
/// words, in the board's order. Only open cards: one that is over (merged,
/// ended, or archived, which needs it to be over) has no thread to move to.
/// The title is matched as in the command palette, and so is a number
/// typed with or without `#`.
pub fn choices<'a>(project: &'a Project, query: &str) -> Vec<&'a Card> {
    let open = project
        .cards
        .iter()
        .filter(|card| !card.is_over() && !card.is_archived());
    if query.trim().is_empty() {
        return open.collect();
    }
    let mut found: Vec<(Reverse<i32>, usize, &Card)> = open
        .enumerate()
        .filter_map(|(at, card)| {
            let title = palette::score(query, &card.title);
            let number = palette::number_score(query, number(card));
            let best = match (title, number) {
                (Some(a), Some(b)) => a.max(b),
                (a, b) => a.or(b)?,
            };
            Some((Reverse(best), at, card))
        })
        .collect();
    found.sort_by_key(|&(score, at, _)| (score, at));
    found.into_iter().map(|(_, _, card)| card).collect()
}

/// The card's issue number, or its pull request's.
fn number(card: &Card) -> Option<u64> {
    card.issue.or(card.pr.as_ref().map(|pr| pr.number))
}

/// The search box over the open cards, the matches with their column's
/// colour, and the keys. A click on a card moves the message there.
fn picker<'a>(project: &'a Project, pick: &'a Picker) -> El<'a> {
    let field = text_input(words::MOVE_SEARCH, &pick.query)
        .id(PICK_ID)
        .on_input(Message::MoveSearch)
        .on_submit(Message::MoveChoose)
        .size(text_size::BODY)
        .padding(sp::FIELD)
        .style(input);
    let found = choices(project, &pick.query);
    let picked = pick.picked.min(found.len().saturating_sub(1));
    let mut list = Column::new().spacing(sp::S2);
    // A card can close while the last page is visible.
    let top = pick.top.min(found.len().saturating_sub(palette::ROWS));
    for (at, card) in found.iter().enumerate().skip(top).take(palette::ROWS) {
        let tag = number(card).map(|n| format!("#{n}")).unwrap_or_default();
        let body = row![
            dot(column_color(card.kind)),
            container(palette::title(&pick.query, &card.title))
                .width(Fill)
                .clip(true),
            text(tag).size(text_size::CAPTION).color(MUTED),
        ]
        .spacing(sp::S10)
        .align_y(Center);
        list = list.push(
            mouse_area(
                button(body)
                    .width(Fill)
                    .padding(sp::BUTTON_SM)
                    .style(nav(at == picked))
                    .on_press(Message::MoveTalk(pick.entry, card.id)),
            )
            .on_enter(Message::MoveHover(at)),
        );
    }
    if found.is_empty() {
        list = list.push(
            container(text(words::MOVE_NONE).size(text_size::BODY).color(MUTED))
                .padding(sp::BUTTON_SM),
        );
    }
    let foot = row![
        palette::keycap(words::KEY_UP),
        palette::keycap(words::KEY_DOWN),
        hint(words::MOVE_KEYS_PICK),
        space::horizontal().width(sp::S8),
        palette::keycap(words::KEY_ENTER),
        hint(words::MOVE_KEYS_MOVE),
        space::horizontal().width(sp::S8),
        palette::keycap(words::KEY_ESC),
        hint(words::MOVE_KEYS_CANCEL),
    ]
    .spacing(sp::S6)
    .align_y(Center);
    // The title, how many cards the search found, and a way out by mouse.
    let head = row![
        text(words::MOVE_TITLE)
            .size(text_size::LABEL)
            .font(bold())
            .color(TEXT)
            .wrapping(Wrapping::None),
        space::horizontal(),
        hint(words::open_cards(found.len())),
        button(text(words::CANCEL).size(text_size::CAPTION).color(MUTED))
            .padding(sp::CHIP)
            .style(nav(false))
            .on_press(Message::MovePick(None)),
    ]
    .spacing(sp::S8)
    .align_y(Center);
    let sheet = column![head, field, list, foot,].spacing(sp::S8);
    container(sheet)
        .width(Fill)
        .padding(sp::S12)
        .style(panel(CARD, LINE, radius::MD))
        .into()
}

/// Small quiet words on one line: a key's meaning, the count.
fn hint<'a>(words: impl text::IntoFragment<'a>) -> iced::widget::Text<'a> {
    text(words)
        .size(text_size::CAPTION)
        .color(MUTED)
        .wrapping(Wrapping::None)
}

/// While the picker is open, Up and Down move through the cards. A box that
/// takes those keys for itself (the message box) keeps them.
pub fn keys() -> iced::Subscription<Message> {
    use iced::keyboard::{Event, Key, key::Named};
    iced::event::listen_with(|event, status, _| match event {
        iced::Event::Keyboard(Event::KeyPressed {
            key: Key::Named(named),
            modifiers,
            ..
        }) if modifiers.is_empty() && status == iced::event::Status::Ignored => match named {
            Named::ArrowUp => Some(Message::MoveStep(-1)),
            Named::ArrowDown => Some(Message::MoveStep(1)),
            _ => None,
        },
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Role, Who};

    fn talk(project: &mut Project, title: &str, who: Who) -> Thread {
        let id = project.cards.iter().find(|c| c.title == title).unwrap().id;
        let chief = project
            .agents
            .iter_mut()
            .find(|a| a.role == Role::Chief)
            .unwrap();
        chief.push(who, "x");
        chief.transcript.last_mut().unwrap().thread = Thread::Card(id);
        Thread::Card(id)
    }

    fn demo() -> Project {
        crate::demo::state().projects.remove(0)
    }

    #[test]
    fn general_is_first_then_needs_you_then_the_newest_talk() {
        let mut project = demo();
        let waiting = talk(&mut project, "Pick final card artwork layout", Who::Agent);
        let old = talk(&mut project, "Gift card purchase page", Who::Agent);
        let new = talk(&mut project, "Checkout accepts gift cards", Who::Agent);
        let chief = project.chief().unwrap();
        let list = lines(&project, chief, Thread::General);
        assert_eq!(list[0].thread, Thread::General);
        // Every needs-you thread comes before every calm one.
        let calm_from = list[1..].iter().position(|l| !l.needs_you).unwrap() + 1;
        assert!(list[1..calm_from].iter().all(|l| l.needs_you));
        assert!(list[calm_from..].iter().all(|l| !l.needs_you));
        let at = |t| list.iter().position(|l| l.thread == t).unwrap();
        assert!(list[at(waiting)].needs_you && at(waiting) < calm_from);
        // Among the calm ones the newest talk is first.
        assert!(!list[at(new)].needs_you && !list[at(old)].needs_you);
        assert!(at(new) < at(old));
    }

    #[test]
    fn unread_counts_the_agents_words_until_the_thread_is_opened() {
        let mut project = demo();
        let title = "Gift card purchase page";
        let thread = talk(&mut project, title, Who::Agent);
        project.mark_read(thread);
        for who in [Who::Agent, Who::User, Who::Agent] {
            talk(&mut project, title, who);
        }
        let chief = project.chief().unwrap();
        // The user's own message is not unread.
        assert_eq!(chief.unread(&project, thread), 2);
        let line = |open| {
            lines(&project, chief, open)
                .into_iter()
                .find(|l| l.thread == thread)
                .unwrap()
        };
        assert_eq!(line(Thread::General).unread, 2);
        // On screen: shown as read.
        assert_eq!(line(thread).unread, 0);
        let card = project.cards.iter().find(|c| c.title == title).unwrap();
        assert_eq!(
            card_line(&project, chief, card, false),
            line(Thread::General)
        );
        assert_eq!(card_line(&project, chief, card, true), line(thread));
        project.mark_read(thread);
        assert_eq!(project.chief().unwrap().unread(&project, thread), 0);
    }

    #[test]
    fn talk_of_a_card_that_is_over_or_gone_shows_in_general() {
        let mut project = demo();
        let title = "Gift card purchase page";
        let thread = talk(&mut project, title, Who::Agent);
        let Thread::Card(id) = thread else { panic!() };
        assert_eq!(project.home(thread), thread);
        // One message read in the card thread, one not yet seen. Opening
        // General meanwhile does not cover the unseen one.
        project.mark_read(thread);
        talk(&mut project, title, Who::Agent);
        project.mark_read(Thread::General);
        project
            .cards
            .iter_mut()
            .find(|c| c.id == id)
            .unwrap()
            .merged = true;
        assert_eq!(project.home(thread), Thread::General);
        // It leaves the list, and its words count as General's.
        let chief = project.chief().unwrap();
        assert!(
            lines(&project, chief, Thread::General)
                .iter()
                .all(|l| l.thread != thread)
        );
        // The read one stays read in General; the unseen one is still unread.
        assert_eq!(chief.unread(&project, Thread::General), 1);
        // Opening General now reads it.
        project.mark_read(Thread::General);
        assert_eq!(
            project.chief().unwrap().unread(&project, Thread::General),
            0
        );
        project.cards.retain(|c| c.id != id);
        assert_eq!(project.home(thread), Thread::General);
    }
}
