//! The thread list of the orchestrator chat (issue #142): General first, then
//! the card threads, the ones that need the user before the rest.

use iced::Center;
use iced::widget::{Row, button, container, row, text};

use super::{El, dot, status_color};
use crate::model::{Agent, Project, Thread};
use crate::status;
use crate::style::{MUTED, ORANGE, TEXT, bold, nav, panel};
use crate::{App, Message};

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
    let count = |thread| {
        if thread == open {
            0
        } else {
            chief.unread(thread)
        }
    };
    let mut cards: Vec<(bool, u64, Line)> = project
        .cards
        .iter()
        .filter(|card| !card.is_over())
        .filter_map(|card| {
            let thread = Thread::Card(card.id);
            let talk = chief.transcript.iter().rev().find(|e| e.thread == thread);
            let needs_you = status::of_card(project, card).needs_you();
            if talk.is_none() && !needs_you && open != thread {
                return None;
            }
            let line = Line {
                thread,
                title: card.title.clone(),
                needs_you,
                unread: count(thread),
            };
            Some((needs_you, talk.map_or(0, |e| e.id), line))
        })
        .collect();
    // Needs the user first, then the newest talk.
    cards.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    let general = Line {
        thread: Thread::General,
        title: "General".to_owned(),
        needs_you: false,
        unread: count(Thread::General),
    };
    std::iter::once(general)
        .chain(cards.into_iter().map(|(_, _, line)| line))
        .collect()
}

pub fn view<'a>(app: &'a App, project: &'a Project, chief: &'a Agent) -> El<'a> {
    let mut list = Row::new().spacing(6);
    for line in lines(project, chief, app.thread) {
        let tint = match line.thread {
            Thread::General => MUTED,
            Thread::Card(id) => project
                .cards
                .iter()
                .find(|c| c.id == id)
                .map_or(MUTED, |c| status_color(&status::of_card(project, c))),
        };
        let mut label = Row::new().spacing(7).align_y(Center).push(dot(tint));
        let title = text(super::cut_title(&line.title, 24).into_owned()).size(12);
        label = label.push(if line.needs_you {
            title.font(bold()).color(ORANGE)
        } else {
            title.color(TEXT)
        });
        if line.unread > 0 {
            label = label.push(
                container(text(line.unread.to_string()).size(11).font(bold()))
                    .padding([1, 6])
                    .style(panel(
                        ORANGE.scale_alpha(0.25),
                        ORANGE.scale_alpha(0.5),
                        8.0,
                    )),
            );
        }
        list = list.push(
            button(row![label])
                .padding([5, 10])
                .style(nav(line.thread == app.thread))
                .on_press(Message::OpenThread(line.thread)),
        );
    }
    container(list.wrap()).padding([8, 14]).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Who;

    #[test]
    fn general_is_first_and_needs_you_threads_come_next() {
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        let project = &mut app.state.projects[0];
        let ids: Vec<u64> = project.cards.iter().map(|c| c.id).collect();
        let chief_at = project
            .agents
            .iter()
            .position(|a| a.role == crate::model::Role::Chief);
        let chief = &mut project.agents[chief_at.unwrap()];
        // Talk in the first two cards; the later one is the newest.
        for id in [ids[0], ids[1]] {
            chief.push(Who::Agent, "hello");
            chief.transcript.last_mut().unwrap().thread = Thread::Card(id);
        }
        let chief = project.chief().unwrap();
        let lines = lines(project, chief, Thread::General);
        assert_eq!(lines[0].thread, Thread::General);
        let order: Vec<(bool, Thread)> =
            lines[1..].iter().map(|l| (l.needs_you, l.thread)).collect();
        // Needs-you threads sort before the rest.
        let first_calm = order.iter().position(|(n, _)| !n).unwrap_or(order.len());
        assert!(order[first_calm..].iter().all(|(n, _)| !n));
        // The newest talk is first among the calm ones.
        let calm: Vec<Thread> = order[first_calm..].iter().map(|(_, t)| *t).collect();
        if calm.contains(&Thread::Card(ids[0])) && calm.contains(&Thread::Card(ids[1])) {
            let a = calm
                .iter()
                .position(|t| *t == Thread::Card(ids[1]))
                .unwrap();
            let b = calm
                .iter()
                .position(|t| *t == Thread::Card(ids[0]))
                .unwrap();
            assert!(a < b);
        }
    }

    #[test]
    fn unread_counts_the_agents_words_until_the_thread_is_opened() {
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        let project = &mut app.state.projects[0];
        let id = project.cards[0].id;
        let chief_at = project
            .agents
            .iter()
            .position(|a| a.role == crate::model::Role::Chief);
        let chief = &mut project.agents[chief_at.unwrap()];
        chief.mark_read(Thread::Card(id));
        for who in [Who::Agent, Who::User, Who::Agent] {
            chief.push(who, "x");
            chief.transcript.last_mut().unwrap().thread = Thread::Card(id);
        }
        // The user's own message is not unread.
        assert_eq!(chief.unread(Thread::Card(id)), 2);
        chief.mark_read(Thread::Card(id));
        assert_eq!(chief.unread(Thread::Card(id)), 0);
        chief.push(Who::Agent, "y");
        chief.transcript.last_mut().unwrap().thread = Thread::Card(id);
        assert_eq!(chief.unread(Thread::Card(id)), 1);
        // On screen: shown as read.
        let chief = project.chief().unwrap();
        let line = lines(project, chief, Thread::Card(id))
            .into_iter()
            .find(|l| l.thread == Thread::Card(id))
            .unwrap();
        assert_eq!(line.unread, 0);
        let line = lines(project, chief, Thread::General)
            .into_iter()
            .find(|l| l.thread == Thread::Card(id))
            .unwrap();
        assert_eq!(line.unread, 1);
    }
}
