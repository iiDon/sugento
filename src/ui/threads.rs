//! The thread list of the orchestrator chat (issue #142): General first, then
//! the card threads, the ones that need the user before the rest.

use std::collections::HashMap;

use crate::focus::button;
use iced::Center;
use iced::widget::{Row, container, row, text};

use super::{El, dot, status_color};
use crate::model::{Agent, Card, Project, Thread};
use crate::status;
use crate::style::{MUTED, ORANGE, TEXT, alpha, bold, nav, panel, radius, sp, text_size};
use crate::{App, Message, words};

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
    if let Some(entry) = app.moving {
        let mut pick = Row::new().spacing(sp::S6).align_y(Center).push(
            text(words::THREAD_MOVE)
                .size(text_size::CAPTION)
                .color(MUTED),
        );
        for card in project.cards.iter().filter(|c| !c.is_over()).take(8) {
            pick = pick.push(
                button(
                    text(super::cut_title(&card.title, 24).into_owned()).size(text_size::CAPTION),
                )
                .padding(sp::BUTTON_SM)
                .style(nav(false))
                .on_press(Message::MoveTalk(entry, card.id)),
            );
        }
        pick = pick.push(
            button(
                text(words::THREAD_CANCEL)
                    .size(text_size::CAPTION)
                    .color(MUTED),
            )
            .padding(sp::BUTTON_SM)
            .style(nav(false))
            .on_press(Message::MovePick(None)),
        );
        all = all.push(pick.wrap());
    }
    container(all).padding([sp::S8, sp::S14]).into()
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
