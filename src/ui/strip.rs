//! The status strip above the chat: five counters and one chip per active
//! task. Everything in it comes from `status`, so nothing is written by an
//! agent and it costs no tokens.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::focus::button;
use iced::widget::{Row, column, container, scrollable, text, tooltip};
use iced::{Background, Border, Center, Color, Fill};

use super::{El, cut_title, offset};
use crate::model::{Card, Project, now};
use crate::status::{self, State};
use crate::style::{BLUE, CARD, GREEN, LINE, MUTED, ORANGE, RED, TEXT, VIOLET, bold, panel};
use crate::{App, Message};

/// The room one counter takes; in a narrow pane they wrap to a second line.
const COUNTER_WIDE: f32 = 66.0;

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
        State::NeedsAnswer { .. } | State::LostToUser => Some(Group::NeedsYou),
        State::Failed(_)
        | State::StoppedEarly(_)
        | State::Paused { .. }
        | State::Lost { .. }
        | State::WaitingFor { .. } => Some(Group::Blocked),
        State::WaitingForReview | State::ChecksRunning { .. } => Some(Group::InReview),
        State::Working { step, .. } if step == "Looking for the pull request" => {
            Some(Group::InReview)
        }
        State::Working { .. } => Some(Group::Running),
        State::Done { .. } => Some(Group::Done),
        // The user's own Stop is no problem, and an ended card is over.
        State::StoppedByUser | State::Closed | State::Ended(_) | State::Idle => None,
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
    if card.is_over() {
        return None;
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
    /// The strip of one project, built at the last look, so that drawing a
    /// frame does not work out every card again.
    built: Option<(usize, Strip)>,
    /// Something happened that may have changed a state.
    stale: bool,
    /// False until the first look: what is there at the start did not change.
    started: bool,
}

impl Watch {
    /// Something happened: look again at the next tick.
    pub fn changed(&mut self) {
        self.stale = true;
    }

    /// Looks if something happened, and twice a second for what time alone
    /// changes (`due` says that half a second has passed).
    pub fn tick(&mut self, due: bool, projects: &[Project], current: Option<usize>) {
        if self.stale || self.built.is_none() || due {
            self.look(projects, current);
        }
    }

    fn look(&mut self, projects: &[Project], current: Option<usize>) {
        self.stale = false;
        let offset = offset();
        let today = day_start(now(), offset);
        self.built =
            current.and_then(|place| Some((place, read(projects.get(place)?, today, offset))));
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

    /// When the last chip of this project that is lit right now goes dark.
    /// Until then the strip asks for about 60 frames a second by itself,
    /// without rebuilding the board (#366).
    pub fn glow_ends(&self, place: usize) -> Option<Instant> {
        let (built, strip) = self.built.as_ref()?;
        if *built != place {
            return None;
        }
        // Merged cards still count towards Done today but have no chip.
        let now = Instant::now();
        strip
            .chips
            .iter()
            .filter_map(|chip| self.lit((place, chip.card)).map(|at| at + PULSE))
            .filter(|end| *end > now)
            .max()
    }

    /// When this chip began to light up, if it was ever lit.
    fn lit(&self, key: (usize, u64)) -> Option<Instant> {
        self.cards.get(&key).and_then(|(_, at)| *at)
    }
}

/// A recent change gets a steady highlight with reduced motion. The
/// ordinary tick clears it without scheduling any animation frames.
fn glow(lit: Option<Instant>, live: bool) -> f32 {
    let Some(at) = lit else {
        return 0.0;
    };
    let part = at.elapsed().as_secs_f32() / PULSE.as_secs_f32();
    if part >= 1.0 {
        0.0
    } else if !live {
        1.0
    } else {
        (part * std::f32::consts::PI).sin()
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
    .width(COUNTER_WIDE)
    .align_x(Center)
    .into()
}

fn chip(chip: &Chip, lit: Option<Instant>, live: bool) -> El<'_> {
    let color = chip.group.color();
    let id = chip.card;
    let look = button(text(chip.name.as_str()).size(11).font(bold()).color(TEXT))
        .padding([2, 8])
        .on_press(Message::OpenCard(id))
        .style(move |_, status| {
            // Only colours and the border change, so the glow is worked
            // out when the chip is drawn, not when the board is built.
            let glow = glow(lit, live);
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
        container(text(chip.about.as_str()).size(12).color(TEXT))
            .padding([5, 9])
            .max_width(280)
            .style(panel(CARD, LINE, 8.0)),
        tooltip::Position::Bottom,
    )
    .gap(6)
    .into()
}

pub fn view(app: &App) -> El<'_> {
    let place = app.state.current.unwrap_or_default();
    let all = match &app.strip.built {
        Some((built, strip)) if *built == place => draw(&app.strip, place, strip, app.live()),
        // Another project was just opened: the next tick builds it.
        _ => column![].into(),
    };
    container(all).width(Fill).padding([8, 14]).into()
}

/// Only animated chips need their own frames.
fn draw<'a>(watch: &'a Watch, place: usize, strip: &'a Strip, live: bool) -> El<'a> {
    let counters = Row::new()
        .push(counter(strip.done_today, "Done today", GREEN))
        .push(counter(strip.running, "Running", BLUE))
        .push(counter(strip.in_review, "In review", VIOLET))
        .push(counter(strip.blocked, "Blocked", ORANGE))
        .push(counter(strip.needs_you, "Needs you", RED))
        .wrap()
        .vertical_spacing(6);
    let mut all = column![counters].spacing(8);
    if !strip.chips.is_empty() {
        let chips = Row::with_children(
            strip
                .chips
                .iter()
                .map(|one| chip(one, watch.lit((place, one.card)), live)),
        )
        .spacing(5)
        .wrap()
        .vertical_spacing(5);
        all = all.push(container(scrollable(chips).width(Fill)).max_height(CHIPS_HIGH));
    }
    let ends = watch.glow_ends(place).filter(|_| live);
    crate::ambient::glide(all, ends)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card_tools::{Ended, Outcome};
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
    fn what_the_user_stopped_or_a_lead_ended_is_no_problem() {
        let mut project = quiet();
        for card in &mut project.cards[1..] {
            card.closed = true;
        }
        let id = project.cards[0].worker;
        project.agent_mut(id).unwrap().stopped_by_user = true;
        let empty = |project: &Project| {
            let strip = read(project, 0, 0);
            // Only the counters of cards: "needs you" also counts leads.
            assert_eq!(numbers(&strip)[..4], [0; 4]);
            assert!(strip.chips.is_empty());
        };
        empty(&project);
        project.agent_mut(id).unwrap().stopped_by_user = false;
        project.agent_mut(id).unwrap().error = "No network.".into();
        project.cards[0].marks.ended = Some(Ended {
            outcome: Outcome::Failed,
            summary: "Not needed.".into(),
            column: 0,
            cancelled_issue: false,
        });
        empty(&project);
    }

    #[test]
    fn a_usage_limit_and_an_early_stop_are_blocked() {
        let blocked = [
            State::Paused { until: 1 },
            State::StoppedEarly("x".into()),
            State::Failed("x".into()),
        ];
        for state in blocked {
            assert_eq!(group(&state), Some(Group::Blocked), "{state:?}");
        }
        assert_eq!(group(&State::StoppedByUser), None);
        assert_eq!(group(&State::Ended(Outcome::Success)), None);
    }

    #[test]
    fn a_chip_pulses_only_when_its_state_changes() {
        let mut projects = vec![quiet()];
        let id = projects[0].cards[0].worker;
        let key = (0, projects[0].cards[0].id);
        projects[0].agent_mut(id).unwrap().busy = true;
        let mut watch = Watch::default();
        watch.look(&projects, Some(0));
        assert_eq!(watch.cards[&key], (Group::Running, None));
        assert!(watch.glow_ends(0).is_none());
        // A new step is not a new state.
        projects[0].agent_mut(id).unwrap().activity = "Testing".into();
        watch.look(&projects, Some(0));
        assert_eq!(watch.cards[&key].1, None);
        projects[0].agent_mut(id).unwrap().busy = false;
        projects[0].cards[0].pr = Some(open_pr("REVIEW_REQUIRED"));
        watch.look(&projects, Some(0));
        let (group, at) = watch.cards[&key];
        assert_eq!(group, Group::InReview);
        assert!(at.is_some() && watch.glow_ends(0).is_some());
        assert!(watch.glow_ends(1).is_none());
        // Lit at once, dark again when its pulse is over.
        assert_eq!(glow(None, true), 0.0);
        assert!(glow(Some(Instant::now() - PULSE / 2), true) > 0.9);
        assert_eq!(glow(Some(Instant::now() - PULSE), true), 0.0);
        // The same state again keeps the time of the change.
        watch.look(&projects, Some(0));
        assert_eq!(watch.cards[&key].1, at);
        projects[0].cards[0].merged = true;
        watch.look(&projects, Some(0));
        assert!(watch.glow_ends(0).is_none());
    }

    #[test]
    fn reduced_motion_highlights_a_change_without_pulsing() {
        let now = Instant::now();
        assert_eq!(glow(None, false), 0.0);
        assert_eq!(glow(Some(now), false), 1.0);
        assert_eq!(glow(Some(now - PULSE / 2), false), 1.0);
        assert_eq!(glow(Some(now - PULSE), false), 0.0);
    }

    #[test]
    fn today_starts_at_local_midnight() {
        assert_eq!(day_start(90_000, 0), 86_400);
        // Three hours ahead: the day began at 21:00 UTC.
        assert_eq!(day_start(80_000, 3 * 3600), 86_400 - 3 * 3600);
    }
}
