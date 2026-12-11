//! The status strip above the chat: five counters and one chip per active
//! task. Everything in it comes from `status`, so nothing is written by an
//! agent and it costs no tokens.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use iced::widget::{Row, button, column, container, scrollable, text, tooltip};
use iced::{Background, Border, Center, Color, Fill};

use super::{El, cut_title, offset};
use crate::model::{Card, Project, now};
use crate::status::{self, State};
use crate::style::{BLUE, CARD, GREEN, LINE, MUTED, ORANGE, RED, TEXT, VIOLET, bold, panel};
use crate::{App, Message};

/// How long a chip lights up after its state changed.
const PULSE: Duration = Duration::from_millis(900);
/// The chips take at most this height; more of them scroll.
const CHIPS_HIGH: f32 = 90.0;

/// The counter a task belongs to, most urgent first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    NeedsYou,
    Blocked,
    InReview,
    Running,
    Done,
}

impl Group {
    fn color(self) -> Color {
        match self {
            Group::NeedsYou => RED,
            Group::Blocked => ORANGE,
            Group::InReview => VIOLET,
            Group::Running => BLUE,
            Group::Done => GREEN,
        }
    }
}

fn group(state: &State) -> Option<Group> {
    match state {
        State::NeedsAnswer { .. } => Some(Group::NeedsYou),
        State::Failed(_)
        | State::StoppedEarly(_)
        | State::StoppedByUser
        | State::Paused { .. }
        | State::WaitingFor { .. } => Some(Group::Blocked),
        State::WaitingForReview | State::ChecksRunning { .. } => Some(Group::InReview),
        State::Working { step, .. } if step == "Looking for the pull request" => {
            Some(Group::InReview)
        }
        State::Working { .. } => Some(Group::Running),
        State::Done { .. } => Some(Group::Done),
        State::Closed | State::Idle => None,
    }
}

/// The group of a card; a merged card is done, whatever its worker does.
fn card_group(project: &Project, card: &Card) -> Option<(Group, State)> {
    if card.closed {
        return None;
    }
    if card.merged {
        return Some((Group::Done, State::Done { ready: false }));
    }
    let state = status::of_card(project, card);
    group(&state).map(|group| (group, state))
}

/// The local midnight that began the day of `at`, in Unix seconds.
fn day_start(at: u64, offset: i64) -> u64 {
    let local = at as i64 + offset;
    (local - local.rem_euclid(86_400) - offset).max(0) as u64
}

struct Chip {
    card: u64,
    group: Group,
    name: String,
    about: String,
}

struct Strip {
    done_today: usize,
    running: usize,
    in_review: usize,
    blocked: usize,
    needs_you: usize,
    chips: Vec<Chip>,
}

fn read(project: &Project, today: u64, offset: i64) -> Strip {
    let mut strip = Strip {
        done_today: 0,
        running: 0,
        in_review: 0,
        blocked: 0,
        // The one number for this, which also counts the leads.
        needs_you: status::needs_you_count(project, None),
        chips: Vec::new(),
    };
    for card in &project.cards {
        let Some((group, state)) = card_group(project, card) else {
            continue;
        };
        match group {
            Group::Done => strip.done_today += usize::from(card.updated >= today),
            Group::Running => strip.running += 1,
            Group::InReview => strip.in_review += 1,
            Group::Blocked => strip.blocked += 1,
            Group::NeedsYou => {}
        }
        // A chip is for a task that still goes on: one that is ready to
        // merge does, a merged or otherwise finished one does not.
        if card.merged || state == (State::Done { ready: false }) {
            continue;
        }
        let name = card.issue.map_or_else(
            || cut_title(&card.title, 14).into_owned(),
            |issue| format!("#{issue}"),
        );
        strip.chips.push(Chip {
            card: card.id,
            group,
            name,
            about: format!("{}\n{}", card.title, state.text(offset)),
        });
    }
    strip.chips.sort_by_key(|chip| (chip.group, chip.card));
    strip
}

/// What each card's chip showed at the last look, so a change can pulse.
#[derive(Default)]
pub struct Watch {
    /// Keyed by project and card: its group, and when that last changed.
    cards: HashMap<(usize, u64), (Group, Option<Instant>)>,
    /// False until the first look: what is there at the start did not change.
    started: bool,
}

impl Watch {
    pub fn look(&mut self, projects: &[Project]) {
        let mut next = HashMap::with_capacity(self.cards.len());
        for (place, project) in projects.iter().enumerate() {
            for card in &project.cards {
                let Some((group, _)) = card_group(project, card) else {
                    continue;
                };
                let key = (place, card.id);
                let changed = match self.cards.get(&key) {
                    Some(&(before, at)) if before == group => at,
                    _ => self.started.then(Instant::now),
                };
                next.insert(key, (group, changed));
            }
        }
        self.cards = next;
        self.started = true;
    }

    /// How strongly the chip is lit: up from 0 to 1 and back, once.
    fn glow(&self, key: (usize, u64)) -> f32 {
        let Some(at) = self.cards.get(&key).and_then(|(_, at)| *at) else {
            return 0.0;
        };
        let part = at.elapsed().as_secs_f32() / PULSE.as_secs_f32();
        if part >= 1.0 {
            0.0
        } else {
            (part * std::f32::consts::PI).sin()
        }
    }
}

fn counter<'a>(many: usize, label: &'a str, color: Color) -> El<'a> {
    let tint = if many > 0 { color } else { MUTED };
    column![
        text(many.to_string()).size(20).font(bold()).color(tint),
        text(label)
            .size(11)
            .color(MUTED)
            .wrapping(text::Wrapping::None),
    ]
    .spacing(1)
    .width(Fill)
    .align_x(Center)
    .into()
}

fn chip<'a>(chip: Chip, glow: f32) -> El<'a> {
    let color = chip.group.color();
    let id = chip.card;
    let look = button(text(chip.name).size(11).font(bold()).color(TEXT))
        .padding([2, 8])
        .on_press(Message::OpenCard(id))
        .style(move |_, status| {
            let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let fill = 0.18 + 0.6 * glow + if hover { 0.12 } else { 0.0 };
            button::Style {
                background: Some(Background::Color(color.scale_alpha(fill.min(1.0)))),
                text_color: TEXT,
                border: Border {
                    color: color.scale_alpha(0.55 + 0.45 * glow),
                    width: 1.0 + glow,
                    radius: 10.0.into(),
                },
                ..button::Style::default()
            }
        });
    tooltip(
        look,
        container(text(chip.about).size(12).color(TEXT))
            .padding([5, 9])
            .max_width(280)
            .style(panel(CARD, LINE, 8.0)),
        tooltip::Position::Bottom,
    )
    .gap(6)
    .into()
}

pub fn view<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let offset = offset();
    let strip = read(project, day_start(now(), offset), offset);
    let counters = Row::new()
        .push(counter(strip.done_today, "Done today", GREEN))
        .push(counter(strip.running, "Running", BLUE))
        .push(counter(strip.in_review, "In review", VIOLET))
        .push(counter(strip.blocked, "Blocked", ORANGE))
        .push(counter(strip.needs_you, "Needs you", RED));
    let mut all = column![counters].spacing(8);
    if !strip.chips.is_empty() {
        let place = app.state.current.unwrap_or_default();
        let chips = Row::with_children(
            strip
                .chips
                .into_iter()
                .map(|one| {
                    let glow = app.strip.glow((place, one.card));
                    chip(one, glow)
                })
                .collect::<Vec<_>>(),
        )
        .spacing(5)
        .wrap()
        .vertical_spacing(5);
        all = all.push(container(scrollable(chips).width(Fill)).max_height(CHIPS_HIGH));
    }
    container(all).width(Fill).padding([8, 14]).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PrInfo;

    /// The demo project with every card quiet and without a pull request.
    fn quiet() -> Project {
        let mut project = crate::demo::state().projects.remove(0);
        for agent in &mut project.agents {
            agent.busy = false;
            agent.needs_user = false;
            agent.inbox.clear();
            agent.error.clear();
            agent.resume = Default::default();
        }
        project.cards.truncate(4);
        for card in &mut project.cards {
            card.merged = false;
            card.closed = false;
            card.pr = None;
            card.done = false;
            card.finished = Some(false);
            card.updated = 1000;
        }
        project
    }

    fn open_pr(review: &str) -> PrInfo {
        PrInfo {
            number: 1,
            branch: "b".into(),
            state: "OPEN".into(),
            review: review.into(),
            mergeable: "MERGEABLE".into(),
            checks_total: 0,
            checks_passed: 0,
            checks_failed: 0,
        }
    }

    fn numbers(strip: &Strip) -> [usize; 5] {
        [
            strip.done_today,
            strip.running,
            strip.in_review,
            strip.blocked,
            strip.needs_you,
        ]
    }

    #[test]
    fn the_counters_and_chips_come_from_the_board() {
        let mut project = quiet();
        let [running, review, asking, merged] = [0, 1, 2, 3].map(|at| project.cards[at].id);
        let worker = |project: &Project, at: usize| project.cards[at].worker;
        let id = worker(&project, 0);
        project.agent_mut(id).unwrap().busy = true;
        project.cards[1].pr = Some(open_pr("REVIEW_REQUIRED"));
        let id = worker(&project, 2);
        let agent = project.agent_mut(id).unwrap();
        agent.needs_user = true;
        crate::question::ask(agent, id, "Which one?", Vec::new());
        project.cards[3].merged = true;

        let strip = read(&project, 1000, 0);
        assert_eq!(numbers(&strip), [1, 1, 1, 0, 1]);
        // Most urgent first; the merged task has no chip.
        let chips: Vec<u64> = strip.chips.iter().map(|c| c.card).collect();
        assert_eq!(chips, [asking, review, running]);
        assert!(!chips.contains(&merged));
        // It was merged before today.
        assert_eq!(read(&project, 1001, 0).done_today, 0);
    }

    #[test]
    fn a_failed_task_is_blocked_and_a_closed_one_is_not_counted() {
        let mut project = quiet();
        for card in &mut project.cards {
            card.closed = true;
        }
        assert_eq!(numbers(&read(&project, 0, 0)), [0; 5]);
        project.cards[0].closed = false;
        let id = project.cards[0].worker;
        project.agent_mut(id).unwrap().error = "No network.".into();
        let strip = read(&project, 0, 0);
        assert_eq!(numbers(&strip), [0, 0, 0, 1, 0]);
        assert!(strip.chips[0].about.ends_with("Problem: No network."));
    }

    #[test]
    fn a_chip_pulses_only_when_its_state_changes() {
        let mut projects = vec![quiet()];
        let id = projects[0].cards[0].worker;
        let key = (0, projects[0].cards[0].id);
        projects[0].agent_mut(id).unwrap().busy = true;
        let mut watch = Watch::default();
        watch.look(&projects);
        assert_eq!(watch.cards[&key], (Group::Running, None));
        // A new step is not a new state.
        projects[0].agent_mut(id).unwrap().activity = "Testing".into();
        watch.look(&projects);
        assert_eq!(watch.cards[&key].1, None);
        projects[0].agent_mut(id).unwrap().busy = false;
        projects[0].cards[0].pr = Some(open_pr("REVIEW_REQUIRED"));
        watch.look(&projects);
        let (group, at) = watch.cards[&key];
        assert_eq!(group, Group::InReview);
        assert!(at.is_some());
        // The same state again keeps the time of the change.
        watch.look(&projects);
        assert_eq!(watch.cards[&key].1, at);
    }

    #[test]
    fn today_starts_at_local_midnight() {
        assert_eq!(day_start(90_000, 0), 86_400);
        // Three hours ahead: the day began at 21:00 UTC.
        assert_eq!(day_start(80_000, 3 * 3600), 86_400 - 3 * 3600);
    }
}
