//! The status strip above the chat: a short list of what needs the user,
//! then what is stuck, each with its task's title and the one thing to do
//! (or why it is stuck). The list is `digest::attention`, the same "needs
//! you" and "stuck" as the away digest and the progress report, so the app
//! has one notion of both. Nothing in it is written by an agent and it costs
//! no tokens. With nothing to say, it takes no room at all.
//!
//! It has no counters: the board's summary row counts the cards (#455).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::focus::button;
use iced::widget::{Column, column, container, row, scrollable, text};
use iced::{Background, Center, Fill};

use super::{El, cut_title, digest_card, fit};
use crate::digest::{self, Line, Mark};
use crate::icons::icon;
use crate::model::{Agent, Project, Role};
use crate::style::{MUTED, TEXT, ghost, icon_size, semibold, sp, text_size};
use crate::{App, Message, words};

/// How long a row lights up after it appeared or changed kind.
const PULSE: Duration = Duration::from_millis(900);
/// The rows shown before "+N more".
pub const ROWS: usize = 3;
/// The whole list, once opened, takes at most this height; more scrolls.
const OPEN_HIGH: f32 = 180.0;
/// About how wide one character of a row is, to cut its words with "…"
/// before they run out of the chat.
const CHAR_W: f32 = 6.2;

/// What a row is about: its card, and whether it is the orchestrator's
/// question (which can be about a card too).
type Key = (Option<u64>, bool);

fn key(line: &Line) -> Key {
    (line.card, line.thread.is_some())
}

/// What each row showed at the last look, so a change can pulse.
#[derive(Default)]
pub struct Watch {
    /// Keyed by project and row: its kind, and when that last changed.
    rows: HashMap<(usize, Key), (Mark, Option<Instant>)>,
    /// The list of one project, built at the last look, so that drawing a
    /// frame does not work out every card again.
    built: Option<(usize, Vec<Line>)>,
    /// Something happened that may have changed a state.
    stale: bool,
    /// False until the first look: what is there at the start did not change.
    started: bool,
    /// The user opened the whole list with "+N more".
    pub open: bool,
}

impl Watch {
    /// Something happened: look again at the next tick.
    pub fn changed(&mut self) {
        self.stale = true;
    }

    /// Will the next tick look again because something happened? With no
    /// project open `built` stays empty for good, so that is not news: only
    /// the first look is.
    pub fn pending(&self) -> bool {
        self.stale || !self.started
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
        let now = crate::model::now();
        let lines =
            current.and_then(|place| Some((place, digest::attention(projects.get(place)?, now))));
        let mut next = HashMap::new();
        if let Some((place, lines)) = &lines {
            if lines.len() <= ROWS {
                self.open = false;
            }
            // Another project's rows are forgotten: opening it again does
            // not light up what was there all along.
            let fresh = self.built.as_ref().is_some_and(|(at, _)| at == place);
            for line in lines {
                let at = (*place, key(line));
                let changed = match self.rows.get(&at) {
                    Some(&(before, when)) if before == line.mark => when,
                    _ => (self.started && fresh).then(Instant::now),
                };
                next.insert(at, (line.mark, changed));
            }
        }
        self.rows = next;
        self.built = lines;
        self.started = true;
    }

    /// When the last row of this project that is lit right now goes dark.
    /// Until then the strip asks for about 60 frames a second by itself,
    /// without rebuilding the board (#366).
    pub fn glow_ends(&self, place: usize) -> Option<Instant> {
        let (built, lines) = self.built.as_ref()?;
        if *built != place {
            return None;
        }
        let now = Instant::now();
        lines
            .iter()
            .filter_map(|line| self.lit((place, key(line))).map(|at| at + PULSE))
            .filter(|end| *end > now)
            .max()
    }

    /// When this row began to light up, if it was ever lit.
    fn lit(&self, at: (usize, Key)) -> Option<Instant> {
        self.rows.get(&at).and_then(|(_, when)| *when)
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

/// The rows of this chat: in a worker's chat only its own task, elsewhere
/// everything of the project.
fn rows<'a>(lines: &'a [Line], agent: &Agent) -> Vec<&'a Line> {
    match agent.role {
        Role::Worker { card, .. } => lines.iter().filter(|l| l.card == Some(card)).collect(),
        Role::Chief | Role::Lead { .. } => lines.iter().collect(),
    }
}

/// What a click on a row does: the orchestrator's question opens in its
/// chat, anything else opens its card.
fn open(line: &Line, place: usize, project: &Project) -> Option<Message> {
    match (line.thread, project.chief()) {
        (Some(_), Some(chief)) => Some(Message::OpenQuestion(place, chief.id)),
        _ => line.card.map(Message::OpenCard),
    }
}

/// The title, cut with "…" so that the words after it keep their room:
/// the one thing to do is short and says what to do, so it keeps up to half
/// of the `chars` the row holds. The card has the full title. The words
/// after it are fitted to what is left when drawn (`fit::line`).
fn title(line: &Line, chars: usize) -> String {
    let what = line.what().chars().count().min(chars / 2);
    let room = chars.saturating_sub(what + 3).max(12);
    cut_title(&line.title, room).into_owned()
}

/// One row. `lit` is when it lit up: the glow is worked out when the row
/// is drawn, not when the board is built, so a pulse costs no rebuild.
fn item<'a>(
    line: &Line,
    msg: Option<Message>,
    chars: usize,
    lit: Option<Instant>,
    live: bool,
) -> El<'a> {
    let (which, color) = digest_card::look(line.mark);
    let what = line.what();
    let mut words = row![
        icon(which, icon_size::SM, color),
        text(title(line, chars))
            .size(text_size::LABEL)
            .font(semibold())
            .color(TEXT)
            .wrapping(text::Wrapping::None),
    ]
    .spacing(sp::S8)
    .align_y(Center);
    if !what.is_empty() {
        let font = iced::Font::DEFAULT;
        words = words.push(fit::line(what.to_owned(), text_size::CAPTION, font, MUTED));
    }
    let base = ghost(false);
    button(words)
        .width(Fill)
        .padding([sp::S4, sp::S8])
        .style(move |theme, status| {
            let mut style = base(theme, status);
            let glow = glow(lit, live);
            if glow > 0.0 {
                style.background = Some(Background::Color(color.scale_alpha(0.25 * glow)));
            }
            style
        })
        .on_press_maybe(msg)
        .into()
}

/// The strip of this chat, or nothing when nothing needs the user here.
pub fn view<'a>(app: &'a App, project: &'a Project, agent: &'a Agent) -> El<'a> {
    let place = app.state.current.unwrap_or_default();
    let watch = &app.strip;
    let lines = match &watch.built {
        Some((built, lines)) if *built == place => rows(lines, agent),
        // Another project was just opened and the next tick builds it.
        _ => Vec::new(),
    };
    if lines.is_empty() {
        return column![].into();
    }
    let live = app.live();
    let room = app.pane_width(crate::Side::Right)
        - 2.0 * sp::S14
        - 2.0 * sp::S8
        - icon_size::SM
        - 2.0 * sp::S8;
    let chars = (room / CHAR_W).max(16.0) as usize;
    let shown = if watch.open { lines.len() } else { ROWS };
    let list = Column::with_children(lines.iter().take(shown).map(|line| {
        let lit = watch.lit((place, key(line)));
        item(line, open(line, place, project), chars, lit, live)
    }))
    .spacing(sp::S2);
    let mut strip = Column::new().spacing(sp::S2);
    strip = if watch.open && lines.len() > ROWS {
        strip.push(container(scrollable(list).width(Fill)).max_height(OPEN_HIGH))
    } else {
        strip.push(list)
    };
    let hidden = lines.len().saturating_sub(ROWS);
    if hidden > 0 {
        let label = if watch.open {
            words::FEWER.to_owned()
        } else {
            words::more(hidden)
        };
        strip = strip.push(
            button(text(label).size(text_size::CAPTION).color(MUTED))
                .padding([sp::S2, sp::S8])
                .style(ghost(false))
                .on_press(Message::StripMore),
        );
    }
    let strip = container(strip)
        .width(Fill)
        .padding([sp::S6, sp::S14 - sp::S8]);
    crate::ambient::glide(strip, watch.glow_ends(place).filter(|_| live))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card_tools::{Ended, Outcome};
    use crate::model::Thread;

    /// The demo project with every card at work and without a pull request:
    /// nothing needs the user and nothing is stuck. (An idle worker whose
    /// task is not done is stuck: it stopped without saying it finished.)
    fn quiet() -> Project {
        let mut project = crate::demo::state().projects.remove(0);
        for agent in &mut project.agents {
            agent.busy = true;
            agent.needs_user = false;
            agent.inbox.clear();
            agent.error.clear();
            agent.transcript.clear();
            agent.stopped_by_user = false;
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
            card.marks.ended = None;
        }
        project
    }

    fn ask(project: &mut Project, at: usize, words: &str) {
        let id = project.cards[at].worker;
        let agent = project.agent_mut(id).unwrap();
        agent.needs_user = true;
        crate::question::ask(agent, id, words, Vec::new());
    }

    fn built(project: &Project) -> Vec<Line> {
        let mut watch = Watch::default();
        watch.look(std::slice::from_ref(project), Some(0));
        watch.built.map(|(_, lines)| lines).unwrap_or_default()
    }

    #[test]
    fn the_strip_lists_exactly_what_the_digest_says_needs_you_in_its_order() {
        let mut project = quiet();
        ask(&mut project, 2, "Which one?");
        ask(&mut project, 0, "Can I add a cache?");
        // The second task has waited longer. Both sit in "Your call", where
        // the board puts a task that asks.
        for (at, when) in [(0, 2000), (2, 1500)] {
            let card = &mut project.cards[at];
            card.kind = crate::model::Kind::NeedsYou;
            card.marks.placed = None;
            let id = card.worker;
            let agent = project.agent_mut(id).unwrap();
            agent.transcript.last_mut().unwrap().at = when;
        }
        let id = project.cards[1].worker;
        let agent = project.agent_mut(id).unwrap();
        agent.busy = false;
        agent.error = "No network.".into();
        let lines = built(&project);
        // The away digest's own "needs you" lines, in its order.
        let mut waiting: Vec<(u64, Option<u64>)> = digest::build(&project, 0)
            .expect("a digest")
            .shown()
            .iter()
            .filter(|l| l.mark == Mark::Waiting)
            .map(|l| (l.at, l.card))
            .collect();
        digest::longest_wait_first(&mut waiting, |(at, _)| *at);
        let waiting: Vec<Option<u64>> = waiting.into_iter().map(|(_, card)| card).collect();
        let strip: Vec<Option<u64>> = lines
            .iter()
            .filter(|l| l.mark == Mark::Waiting)
            .map(|l| l.card)
            .collect();
        assert_eq!(strip, waiting);
        // In the order Ctrl+J and the palette go through them (#464).
        let jumps: Vec<Option<u64>> = crate::palette::waiting(std::slice::from_ref(&project))
            .into_iter()
            .filter_map(|go| match go {
                crate::palette::Go::Card(_, card) => Some(Some(card)),
                _ => None,
            })
            .filter(|card| strip.contains(card))
            .collect();
        assert_eq!(jumps, strip);
        assert_eq!(
            strip,
            [Some(project.cards[2].id), Some(project.cards[0].id)]
        );
        // What needs the user comes before what is stuck.
        let marks: Vec<Mark> = lines.iter().map(|l| l.mark).collect();
        assert_eq!(marks, [Mark::Waiting, Mark::Waiting, Mark::Failed]);
        // Plain words: the title and one thing to do, no issue numbers.
        assert_eq!(lines[1].what(), "Choose Allow or Deny");
        assert!(lines[0].text.contains(&lines[0].title));
        assert_eq!(lines[2].what(), "No network");
        assert!(lines.iter().all(|l| !l.title.starts_with('#')));
    }

    #[test]
    fn equal_waits_put_the_card_before_the_orchestrator_as_in_ctrl_j() {
        use crate::palette::Go;
        let mut project = quiet();
        ask(&mut project, 0, "Which one?");
        let chief = project.chief().unwrap().id;
        crate::ask_user(&mut project, chief, "Ship now?", vec![]);
        let card = &mut project.cards[0];
        card.kind = crate::model::Kind::NeedsYou;
        card.marks.placed = None;
        let id = card.id;
        for agent in [card.worker, chief] {
            let agent = project.agent_mut(agent).unwrap();
            agent.transcript.last_mut().unwrap().at = 100;
        }
        let lines = built(&project);
        assert_eq!(lines[0].card, Some(id));
        assert_eq!(lines[1].thread, Some(Thread::General));
        let jumps = crate::palette::waiting(std::slice::from_ref(&project));
        assert_eq!(jumps[0], Go::Card(project.key, id));
        assert_eq!(jumps[1], Go::Question(project.key, chief));
    }

    #[test]
    fn the_strip_is_empty_when_nothing_needs_the_user() {
        let project = quiet();
        assert!(built(&project).is_empty());
        // Work that goes on, is done or was stopped by the user needs no one.
        let mut project = quiet();
        project.cards[1].merged = true;
        let id = project.cards[2].worker;
        project.agent_mut(id).unwrap().stopped_by_user = true;
        project.cards[3].marks.ended = Some(Ended {
            outcome: Outcome::Failed,
            summary: "Not needed.".into(),
            column: 0,
            cancelled_issue: false,
        });
        assert!(built(&project).is_empty());
        // No project open: no strip.
        let mut watch = Watch::default();
        watch.look(&[project], None);
        assert!(watch.built.is_none());
    }

    #[test]
    fn a_worker_sees_only_its_own_task() {
        let mut project = quiet();
        ask(&mut project, 0, "Which one?");
        ask(&mut project, 1, "And this one?");
        let lines = built(&project);
        let worker = project.agent(project.cards[1].worker).unwrap();
        let mine = rows(&lines, worker);
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].card, Some(project.cards[1].id));
        let chief = project.chief().unwrap();
        assert_eq!(rows(&lines, chief).len(), 2);
    }

    #[test]
    fn a_row_opens_its_card_and_the_orchestrators_question_its_chat() {
        let mut project = quiet();
        ask(&mut project, 0, "Which one?");
        let chief = project.chief().unwrap().id;
        let agent = project.agent_mut(chief).unwrap();
        crate::question::ask(agent, 9, "Go on?", vec!["Yes".into(), "No".into()]);
        let lines = built(&project);
        assert_eq!(lines.len(), 2);
        let asked = lines.iter().find(|l| l.thread.is_some()).unwrap();
        assert_eq!(asked.thread, Some(Thread::General));
        assert_eq!(asked.title, "Orchestrator");
        assert!(matches!(
            open(asked, 0, &project),
            Some(Message::OpenQuestion(0, id)) if id == chief
        ));
        let card = lines.iter().find(|l| l.thread.is_none()).unwrap();
        let id = project.cards[0].id;
        assert!(matches!(open(card, 0, &project), Some(Message::OpenCard(c)) if c == id));
    }

    #[test]
    fn a_long_title_is_cut_with_an_ellipsis_to_leave_room_for_what_to_do() {
        let line = Line {
            mark: Mark::Waiting,
            text: "Needs you: Choose the gift card amounts for every shop. Answer in chat".into(),
            title: "Choose the gift card amounts for every shop".into(),
            card: Some(1),
            thread: None,
            at: 0,
        };
        assert_eq!(line.what(), "Answer in chat");
        assert_eq!(title(&line, 80), line.title);
        let cut = title(&line, 40);
        assert!(cut.ends_with('\u{2026}'), "{cut}");
        assert!(cut.chars().count() + 3 + line.what().chars().count() <= 40);
        // A tiny row still names the task.
        assert_eq!(title(&line, 10), "Choose the\u{2026}");
    }

    #[test]
    fn a_row_pulses_only_when_it_appears_or_changes_kind() {
        let mut projects = vec![quiet()];
        ask(&mut projects[0], 0, "Which one?");
        let key = (0, (Some(projects[0].cards[0].id), false));
        let mut watch = Watch::default();
        watch.look(&projects, Some(0));
        // What is there at the start did not change.
        assert_eq!(watch.rows[&key], (Mark::Waiting, None));
        assert!(watch.glow_ends(0).is_none());
        // A new one lights up, and stays lit while it stays the same.
        ask(&mut projects[0], 1, "And this one?");
        watch.look(&projects, Some(0));
        let new = (0, (Some(projects[0].cards[1].id), false));
        let at = watch.rows[&new].1;
        assert!(at.is_some() && watch.glow_ends(0).is_some());
        assert!(watch.glow_ends(1).is_none());
        watch.look(&projects, Some(0));
        assert_eq!(watch.rows[&new].1, at);
        assert_eq!(watch.rows[&key].1, None);
        // Lit at once, dark again when its pulse is over.
        assert_eq!(glow(None, true), 0.0);
        assert!(glow(Some(Instant::now() - PULSE / 2), true) > 0.9);
        assert_eq!(glow(Some(Instant::now() - PULSE), true), 0.0);
    }

    #[test]
    fn with_no_project_open_the_first_look_is_the_only_news() {
        let mut watch = Watch::default();
        assert!(watch.pending());
        watch.tick(false, &[], None);
        // Nothing is built without a project, and that must not keep the
        // slow tick at once a second (#526).
        assert!(watch.built.is_none());
        assert!(!watch.pending());
        watch.changed();
        assert!(watch.pending());
        watch.tick(false, &[], None);
        assert!(!watch.pending());
    }

    #[test]
    fn reduced_motion_highlights_a_change_without_pulsing() {
        let now = Instant::now();
        assert_eq!(glow(None, false), 0.0);
        assert_eq!(glow(Some(now), false), 1.0);
        assert_eq!(glow(Some(now - PULSE / 2), false), 1.0);
        assert_eq!(glow(Some(now - PULSE), false), 0.0);
    }
}
