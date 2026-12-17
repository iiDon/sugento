//! The map at the top: the orchestrator, a line down to each repo's lead,
//! and dots that travel along a line when work goes down or a report comes up.
//! When a lead starts a worker, a spark runs down the line, the lead flashes,
//! and the spark drops onto the board where the new card appears.
//!
//! The map is a short strip of its own above the boards (#454). It is scaled
//! to the strip's width, apart from the board zoom, so the whole team shows
//! at once; its text is never drawn smaller than [`MIN_TEXT`]. With too
//! little room it scrolls sideways instead.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use iced::widget::canvas::{self, Frame, Path, Stroke};
use iced::{Color, Point, Rectangle, Renderer, Size, Theme, Vector, mouse};

use crate::Message;
use crate::ambient;
use crate::model::{AgentId, Provider};
use crate::style::{
    BG, BLUE, GREEN, LINE, MUTED, ORANGE, SHADOW_CARD, TASK, TASK_LINE, TEXT, VIOLET, bold, mix,
    radius, semibold, sp, text_size,
};

/// The map's own height, before it is scaled to the strip.
pub const HEIGHT: f32 = 156.0;
const CHIEF_Y: f32 = 46.0;
const LEAD_Y: f32 = 122.0;
const CHIEF_R: f32 = 28.0;
const LEAD_R: f32 = 18.0;
/// The strip above the boards is never taller than this.
pub const STRIP_MAX_H: f32 = 140.0;
/// No text on the map, and no card text after Fit, is drawn smaller than
/// this many pixels.
pub const MIN_TEXT: f32 = 10.0;
/// The smallest text on the map: the state line under a name.
const SMALL_TEXT: f32 = 12.0;
/// The map is never drawn smaller than this, so its text stays readable.
pub const MIN_SCALE: f32 = MIN_TEXT / SMALL_TEXT;
/// Room at both ends of the strip, before scaling.
const MARGIN: f32 = 12.0;
/// The least room between two leads and their words, before scaling.
const LEAD_GAP: f32 = 20.0;
/// How far a spinner's phase goes in a second (the old 0.01 per 33 ms tick).
const SPIN: f32 = 0.01 / 0.033;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mood {
    Idle,
    Busy,
    NeedsUser,
}

pub struct Node {
    pub id: AgentId,
    pub x: f32,
    pub title: String,
    /// What the agent is doing, in a word: shown as a coloured chip.
    pub state: (String, Mood),
    /// A second, grey chip: the model, or how many tasks.
    pub info: String,
    /// The tool the agent runs on: a badge on its circle.
    pub mark: Option<Provider>,
    pub mood: Mood,
    pub selected: bool,
    /// Drawn fainter: the repo's board is not on screen right now.
    pub dim: bool,
    /// The repo of a team lead; `None` for the orchestrator.
    pub repo: Option<usize>,
    /// One small moon per task of this lead, in the colour of its column.
    pub moons: Vec<Color>,
}

/// What moves on one lead's line.
pub struct Flow {
    /// A single message on its way: position from the orchestrator (0) to
    /// the lead (1), and whether it travels down.
    pub pulse: Option<(f32, bool)>,
    /// Workers being started right now, each from 0 (asked for) to 1 (on
    /// the board).
    pub births: Vec<f32>,
}

pub struct MapView {
    /// Width of the viewport, even when the drawing scrolls sideways.
    pub viewport: f32,
    pub chief: Option<Node>,
    pub leads: Vec<Node>,
    pub flows: Vec<Flow>,
    /// Idle maps keep geometry only for the lifetime of this view. A new
    /// agent state, selection, zoom or theme builds a new view even when
    /// two rebuilds read exactly the same clock. Cache::draw checks size.
    pub idle: Option<(f32, canvas::Cache)>,
    /// Everything is drawn this many times bigger.
    pub zoom: f32,
}

/// Where everything on the map goes in a strip of a given width.
#[derive(Debug, Clone, PartialEq)]
pub struct Framing {
    /// Everything is drawn this many times bigger; never below
    /// [`MIN_SCALE`].
    pub scale: f32,
    /// The size of the drawing on screen. Wider than the strip means the
    /// strip scrolls sideways.
    pub size: Size,
    /// Where the orchestrator stands, before scaling.
    pub chief_x: f32,
    /// Where each lead stands, before scaling, in the order given.
    pub lead_xs: Vec<f32>,
}

/// Shaping a paragraph takes the font system's write lock. Reuse its width
/// across rebuilds and live redraws, including while a pane slides. Only
/// three font/size pairs are used, and changing labels cannot grow forever.
fn measure(words: &str, size: f32, font: iced::Font) -> f32 {
    thread_local! {
        static WIDTHS: RefCell<HashMap<(u32, iced::Font), HashMap<String, f32>>> =
            RefCell::new(HashMap::new());
    }
    WIDTHS.with_borrow_mut(|all| {
        let widths = all.entry((size.to_bits(), font)).or_default();
        if let Some(&width) = widths.get(words) {
            return width;
        }
        if widths.len() >= 256 {
            widths.clear();
        }
        let width = crate::ui::words_width(words, size, font, f32::INFINITY);
        widths.insert(words.to_owned(), width);
        width
    })
}

/// How far a node with its name and state line reaches to its left and to
/// its right, before scaling.
pub fn reach(node: &Node, is_chief: bool) -> (f32, f32) {
    let radius = if is_chief { CHIEF_R } else { LEAD_R };
    let orbit = orbit_of(radius, is_chief);
    let title_size = if is_chief { 17.0 } else { 14.0 };
    let title = measure(&node.title, title_size, bold());
    // The status dot, the state, and " · " with the model or tasks.
    let mut line = 14.0 + measure(&node.state.0, SMALL_TEXT, iced::Font::DEFAULT);
    if !node.info.is_empty() {
        line += measure(
            &format!(" · {}", node.info),
            SMALL_TEXT,
            iced::Font::DEFAULT,
        );
    }
    // An orbit dot sticks out 5 px past the orbit.
    (orbit + 5.0, orbit + label_gap(is_chief) + title.max(line))
}

/// Lays the map out in a strip `width` pixels wide: the orchestrator in the
/// middle on top, the leads in a row under it with the spare room shared
/// out between them. Scaled so it fits the strip's width and height, but
/// never below [`MIN_SCALE`]; then it is wider than the strip and scrolls.
pub fn frame(width: f32, chief: Option<&Node>, leads: &[Node]) -> Framing {
    let reaches: Vec<(f32, f32)> = leads.iter().map(|lead| reach(lead, false)).collect();
    let row: f32 = reaches
        .iter()
        .map(|(left, right)| left + right)
        .sum::<f32>()
        + LEAD_GAP * leads.len().saturating_sub(1) as f32;
    let chief_reach = chief.map(|chief| reach(chief, true));
    let top = chief_reach.map_or(0.0, |(left, right)| left + right);
    let needed = row.max(top) + 2.0 * MARGIN;
    let scale = (STRIP_MAX_H / HEIGHT)
        .min(1.0)
        .min(width.max(1.0) / needed)
        .max(MIN_SCALE);
    let room = (width / scale).max(needed);
    // Keep the full minimum gap between neighbours, even at the
    // narrowest scale. Only the remaining space goes around each lead.
    let spare = (room - 2.0 * MARGIN - row) / leads.len().max(1) as f32;
    let mut at = MARGIN;
    let lead_xs = reaches
        .iter()
        .map(|(left, right)| {
            let x = at + spare / 2.0 + left;
            at += spare + left + right + LEAD_GAP;
            x
        })
        .collect();
    // The orchestrator stands in the middle, unless its words would run
    // off the right end.
    let chief_x = chief_reach.map_or(room / 2.0, |(left, right)| {
        (room / 2.0).min(room - MARGIN - right).max(MARGIN + left)
    });
    Framing {
        scale,
        size: Size::new(room * scale, HEIGHT * scale),
        chief_x,
        lead_xs,
    }
}

impl MapView {
    /// Places the nodes for a strip `width` pixels wide and returns the
    /// size of the drawing on screen.
    pub fn frame(&mut self, width: f32) -> Size {
        self.viewport = width;
        let framing = frame(width, self.chief.as_ref(), &self.leads);
        if let Some(chief) = &mut self.chief {
            chief.x = framing.chief_x;
        }
        for (lead, x) in self.leads.iter_mut().zip(&framing.lead_xs) {
            lead.x = *x;
        }
        self.zoom = framing.scale;
        framing.size
    }

    fn spots(&self) -> impl DoubleEndedIterator<Item = (&Node, Point, f32, bool)> {
        let chief = self
            .chief
            .iter()
            .map(|node| (node, Point::new(node.x, CHIEF_Y), CHIEF_R, true));
        let leads = self
            .leads
            .iter()
            .map(|node| (node, Point::new(node.x, LEAD_Y), LEAD_R, false));
        chief.chain(leads)
    }

    fn hit(&self, at: Point) -> Option<&Node> {
        // Labels extend to the right. Only the nearest eligible node on
        // this row needs its label checked, even on a long strip.
        let (node, center, radius, chief) = self.spots().rev().find(|(_, center, radius, _)| {
            (at.y - center.y).abs() <= radius + 6.0 && at.x >= center.x - radius - 6.0
        })?;
        let label = (at.y - center.y).abs() <= 22.0
            && at.x >= center.x
            && at.x <= center.x + reach(node, chief).1;
        (label || center.distance(at) <= radius + 6.0).then_some(node)
    }
}

impl canvas::Program<Message> for MapView {
    type State = ();

    fn update(
        &self,
        _state: &mut (),
        event: &iced::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        // Left click opens the chat; right click opens the manage popup.
        if let iced::Event::Mouse(mouse::Event::ButtonPressed(button)) = event {
            let at = cursor.position_in(bounds)?;
            let node = self.hit(Point::new(at.x / self.zoom, at.y / self.zoom))?;
            // A lead's click also brings its board into view.
            let message = match (button, node.repo) {
                (mouse::Button::Left, Some(repo)) => {
                    Message::ShowLead(node.id, repo, self.viewport)
                }
                (mouse::Button::Left, None) => Message::SelectAgent(node.id),
                (mouse::Button::Right, _) => Message::OpenAgent(node.id),
                _ => return None,
            };
            return Some(canvas::Action::publish(message).and_capture());
        }
        None
    }

    fn draw(
        &self,
        _state: &(),
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        if let Some((time, cache)) = &self.idle {
            return vec![cache.draw(renderer, bounds.size(), |frame| self.paint(frame, *time))];
        }
        let mut frame = Frame::new(renderer, bounds.size());
        self.paint(&mut frame, ambient::clock());
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &(),
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        let over = cursor
            .position_in(bounds)
            .and_then(|at| self.hit(Point::new(at.x / self.zoom, at.y / self.zoom)))
            .is_some();
        if over {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }
}

impl MapView {
    /// Draws the whole map as it is at `time`.
    fn paint(&self, frame: &mut Frame, time: f32) {
        frame.scale(self.zoom);
        if let Some(chief) = &self.chief {
            let center = Point::new(chief.x, CHIEF_Y);
            let from = Point::new(chief.x, CHIEF_Y + CHIEF_R);
            for (lead, flow) in self.leads.iter().zip(&self.flows) {
                let to = Point::new(lead.x, LEAD_Y - LEAD_R);
                // Leaves the orchestrator going straight down and arrives at
                // the lead going straight down, like a tidy org chart.
                let drop = to.y - from.y;
                let c1 = Point::new(from.x, from.y + drop * 0.82);
                let c2 = Point::new(to.x, to.y - drop * 0.86);
                let line = Path::new(|builder| {
                    builder.move_to(from);
                    builder.bezier_curve_to(c1, c2, to);
                });
                let fade = if lead.dim { 0.5 } else { 1.0 };
                frame.stroke(
                    &line,
                    Stroke::default()
                        .with_color(LINE.scale_alpha(fade))
                        .with_width(2.0),
                );
                // A real message on its way: blue from the orchestrator
                // down to the lead, green from the lead up with a report.
                if let Some((t, down)) = flow.pulse {
                    let color = if down { BLUE } else { GREEN };
                    let bright = mix(color, Color::WHITE, 0.6);
                    let gone = if down { t } else { 1.0 - t };
                    // The sender gives a small kick when it leaves.
                    if gone < 0.25 {
                        let k = gone / 0.25;
                        let (at, r) = if down {
                            (center, CHIEF_R)
                        } else {
                            (Point::new(lead.x, LEAD_Y), LEAD_R)
                        };
                        frame.stroke(
                            &Path::circle(at, r + 5.0 + 12.0 * k),
                            Stroke::default()
                                .with_color(color.scale_alpha(0.7 * (1.0 - k)))
                                .with_width(2.0),
                        );
                    }
                    // The line lights up behind the message.
                    let lit = Path::new(|builder| {
                        for step in 0..=12 {
                            let back = step as f32 * 0.02;
                            let at = if down { t - back } else { t + back };
                            let dot = bezier(from, c1, c2, to, at.clamp(0.0, 1.0));
                            if step == 0 {
                                builder.move_to(dot);
                            } else {
                                builder.line_to(dot);
                            }
                        }
                    });
                    frame.stroke(
                        &lit,
                        Stroke::default()
                            .with_color(color.scale_alpha(0.55))
                            .with_width(3.0)
                            .with_line_cap(canvas::LineCap::Round),
                    );
                    let head = bezier(from, c1, c2, to, t);
                    frame.fill(&Path::circle(head, 16.0), color.scale_alpha(0.10));
                    frame.fill(&Path::circle(head, 10.0), color.scale_alpha(0.25));
                    frame.fill(&Path::circle(head, 5.0), bright);
                    frame.fill(&Path::circle(head, 2.2), Color::WHITE);
                    // The receiver flashes when it arrives.
                    if gone > 0.8 {
                        let k = (gone - 0.8) / 0.2;
                        let (at, r) = if down {
                            (Point::new(lead.x, LEAD_Y), LEAD_R)
                        } else {
                            (center, CHIEF_R)
                        };
                        frame.fill(&Path::circle(at, r + 10.0), color.scale_alpha(0.18 * k));
                        frame.stroke(
                            &Path::circle(at, r + 4.0 + 16.0 * k),
                            Stroke::default()
                                .with_color(color.scale_alpha(0.9 * (1.0 - k * 0.6)))
                                .with_width(2.5),
                        );
                    }
                }
                for &birth in &flow.births {
                    let lead_center = Point::new(lead.x, LEAD_Y);
                    draw_birth(frame, birth, center, lead_center, [from, c1, c2, to]);
                }
            }
        }
        // Workers being started right now: all of them for the
        // orchestrator, and each lead's own.
        let all: Vec<f32> = self
            .flows
            .iter()
            .flat_map(|flow| flow.births.iter().copied())
            .collect();
        let mut lead_at = 0;
        for (node, center, radius, is_chief) in self.spots() {
            let births: &[f32] = if is_chief {
                &all
            } else {
                lead_at += 1;
                self.flows
                    .get(lead_at - 1)
                    .map_or(&[], |flow| flow.births.as_slice())
            };
            draw_node(frame, node, center, radius, is_chief, time, births);
        }
    }
}

/// How big an orbiting dot is while a worker is being started (`p` from 0
/// to 1): it leaves at `leave`, and a new one pops back at the end.
fn spent(p: f32, leave: f32) -> f32 {
    if p < leave {
        1.0
    } else if p < leave + 0.08 {
        1.0 - (p - leave) / 0.08
    } else if p < 0.78 {
        0.0
    } else {
        // Grows back with a little overshoot.
        let t = (p - 0.78) / 0.22;
        t * (1.0 + 0.6 * (1.0 - t))
    }
}

/// A glowing dot on its way round a node, with a short tail.
fn orbit_dot(frame: &mut Frame, center: Point, orbit: f32, angle: f32, color: Color, size: f32) {
    if size <= 0.01 {
        return;
    }
    // A crisp round dot with a dark rim, so it sits cleanly on the track.
    let at = Point::new(
        center.x + angle.cos() * orbit,
        center.y + angle.sin() * orbit,
    );
    frame.fill(&Path::circle(at, 4.6 * size), BG);
    frame.fill(
        &Path::circle(at, 2.9 * size),
        color.scale_alpha(size.min(1.0)),
    );
}

fn draw_node(
    frame: &mut Frame,
    node: &Node,
    center: Point,
    radius: f32,
    is_chief: bool,
    time: f32,
    births: &[f32],
) {
    use std::f32::consts::TAU;
    let fade = if node.dim { 0.4 } else { 1.0 };
    let accent = match (node.mood, is_chief) {
        (Mood::NeedsUser, _) => ORANGE,
        (Mood::Busy, _) => BLUE,
        (Mood::Idle, true) => VIOLET,
        (Mood::Idle, false) => GREEN,
    };
    let busy = node.mood == Mood::Busy;
    let orbit = orbit_of(radius, is_chief);
    let spin = time * if busy { 2.6 } else { 0.5 };

    // The orbit: a thin track, a soft sweep that goes round like a
    // loader (faster while the agent works), and dots that sit on it.
    frame.stroke(
        &Path::circle(center, orbit),
        Stroke::default()
            .with_color(TEXT.scale_alpha(0.08 * fade))
            .with_width(1.0),
    );
    let (slices, sweep) = (18, if busy { 2.4 } else { 1.3 });
    for slice in 0..slices {
        // From the faint tail (0) to the bright head (1).
        let k = slice as f32 / slices as f32;
        let from = spin + k * sweep;
        let piece = Path::new(|builder| {
            builder.arc(canvas::path::Arc {
                center,
                radius: orbit,
                start_angle: iced::Radians(from),
                end_angle: iced::Radians(from + sweep / slices as f32 + 0.02),
            });
        });
        frame.stroke(
            &piece,
            Stroke::default()
                .with_color(accent.scale_alpha(k * k * 0.9 * fade))
                .with_width(2.0),
        );
    }
    // The orchestrator carries six dots. A lead carries one per task, in
    // the colour of its column, and spare ones so there are at least four.
    // Starting a worker spends a dot; a new one grows back.
    let count = if is_chief {
        6
    } else {
        node.moons.len().clamp(4, 12)
    };
    for place in 0..count {
        let (color, size) = if is_chief {
            (
                mix(accent, Color::WHITE, 0.35),
                births.get(place).map_or(1.0, |&p| spent(p, 0.0)),
            )
        } else {
            (
                node.moons
                    .get(place)
                    .copied()
                    .unwrap_or(mix(BG, accent, 0.55)),
                births
                    .get(count - 1 - place)
                    .map_or(1.0, |&p| spent(p, 0.3)),
            )
        };
        orbit_dot(
            frame,
            center,
            orbit,
            -spin * 0.3 + place as f32 / count as f32 * TAU,
            color,
            size * fade,
        );
    }

    // The node itself: a living orb. Three colours flow across it and the
    // flow turns slowly (faster while the agent works); a darker edge and
    // a soft shine give it depth.
    let r = radius * 0.94;
    let disc = Path::circle(center, r);
    let rgb = Color::from_rgb;
    let (first, second, third) = match (node.mood, is_chief) {
        (Mood::NeedsUser, _) => (rgb(1.0, 0.78, 0.25), ORANGE, rgb(0.95, 0.33, 0.36)),
        (Mood::Busy, _) => (rgb(0.35, 0.85, 1.0), BLUE, VIOLET),
        (Mood::Idle, true) => (rgb(0.45, 0.72, 1.0), VIOLET, rgb(0.95, 0.47, 0.78)),
        (Mood::Idle, false) => (rgb(0.62, 0.93, 0.42), GREEN, rgb(0.16, 0.74, 0.78)),
    };
    if node.selected {
        frame.stroke(
            &Path::circle(center, r + 4.0),
            Stroke::default()
                .with_color(accent.scale_alpha(0.8 * fade))
                .with_width(1.5),
        );
    }
    frame.fill(
        &Path::circle(Point::new(center.x, center.y + 3.0), r),
        Color::BLACK.scale_alpha(0.4 * fade),
    );
    frame.fill(&disc, BG);
    if is_chief {
        // The orchestrator is the Sugento logo in a circle: a dark disc,
        // a ring in the colour of its state, and the mark itself drawn
        // from the same shapes as the logo file.
        frame.fill(&disc, mix(BG, accent, 0.14 * fade));
        frame.stroke(
            &Path::circle(center, r - 1.0),
            Stroke::default()
                .with_color(accent.scale_alpha(fade))
                .with_width(2.0),
        );
        // The logo is drawn on a 256 grid; `k` shrinks it to fit.
        let k = r * 1.12 / 164.0;
        let at =
            |x: f32, y: f32| Point::new(center.x + (x - 128.0) * k, center.y + (y - 128.0) * k);
        let ink = Color::from_rgb8(0x8B, 0x7C, 0xF6).scale_alpha(fade);
        let pi = std::f32::consts::PI;
        let route = Path::new(|builder| {
            builder.arc(canvas::path::Arc {
                center: at(128.0, 88.0),
                radius: 40.0 * k,
                start_angle: iced::Radians(-pi / 6.0),
                end_angle: iced::Radians(-pi * 1.5),
            });
            builder.arc(canvas::path::Arc {
                center: at(128.0, 168.0),
                radius: 40.0 * k,
                start_angle: iced::Radians(-pi / 2.0),
                end_angle: iced::Radians(pi * 5.0 / 6.0),
            });
        });
        frame.stroke(
            &route,
            Stroke::default()
                .with_color(ink)
                .with_width(24.0 * k)
                .with_line_cap(canvas::LineCap::Round),
        );
        frame.fill(&Path::circle(at(162.64, 68.0), 22.0 * k), ink);
        frame.fill(&Path::circle(at(93.36, 188.0), 22.0 * k), ink);
    } else {
        let turn = time * if busy { 1.5 } else { 0.4 };
        let reach = Vector::new(turn.cos() * r, turn.sin() * r);
        frame.fill(
            &disc,
            canvas::gradient::Linear::new(center - reach, center + reach)
                .add_stop(0.0, first.scale_alpha(fade))
                .add_stop(0.5, second.scale_alpha(fade))
                .add_stop(1.0, third.scale_alpha(fade)),
        );
        // Darker towards the edge, like a ball.
        for ring in 0..7 {
            let k = 1.0 - ring as f32 / 7.0;
            frame.stroke(
                &Path::circle(center, r - 0.6 - ring as f32 * 1.1),
                Stroke::default()
                    .with_color(Color::BLACK.scale_alpha(0.2 * k * k * fade))
                    .with_width(1.3),
            );
        }
        // A soft shine up and to the left, and a thin bright rim.
        let shine = Point::new(center.x - r * 0.3, center.y - r * 0.36);
        frame.fill(
            &Path::circle(shine, r * 0.42),
            Color::WHITE.scale_alpha(0.13 * fade),
        );
        frame.fill(
            &Path::circle(shine, r * 0.2),
            Color::WHITE.scale_alpha(0.16 * fade),
        );
        frame.stroke(
            &disc,
            Stroke::default()
                .with_color(Color::WHITE.scale_alpha(0.3 * fade))
                .with_width(1.0),
        );
        let ink = Color::WHITE.scale_alpha(0.96 * fade);
        // The repo's first letter, like an avatar.
        let letter: String = node
            .title
            .chars()
            .next()
            .map(|c| c.to_uppercase().collect())
            .unwrap_or_default();
        frame.fill_text(canvas::Text {
            content: letter,
            position: center,
            color: ink,
            size: 16.0.into(),
            font: bold(),
            align_x: iced::alignment::Horizontal::Center.into(),
            align_y: iced::alignment::Vertical::Center,
            ..canvas::Text::default()
        });
    }
    if node.mood == Mood::NeedsUser {
        // A ring that grows and fades: this agent is waiting for you.
        let beat = (time * 0.9).fract();
        frame.stroke(
            &Path::circle(center, radius + 6.0 + 16.0 * beat),
            Stroke::default()
                .with_color(ORANGE.scale_alpha((1.0 - beat) * 0.8 * fade))
                .with_width(2.0),
        );
    }

    if let Some(provider) = node.mark {
        let size = if is_chief { 9.0 } else { 7.5 };
        let at = center + Vector::new(radius * 0.72, radius * 0.72);
        crate::icons::draw_provider_mark(frame, provider, at, size, fade);
    }

    // The name, and under it one line: a status dot, what the agent is
    // doing, and its model or number of tasks.
    let left = center.x + orbit + label_gap(is_chief);
    let title_size = if is_chief { 17.0 } else { 14.0 };
    let top = center.y - (title_size + 22.0) / 2.0;
    frame.fill_text(canvas::Text {
        content: node.title.clone(),
        position: Point::new(left, top),
        color: TEXT.scale_alpha(fade),
        size: title_size.into(),
        font: bold(),
        ..canvas::Text::default()
    });
    let (state, mood) = &node.state;
    let status_color: Color = match mood {
        Mood::NeedsUser => ORANGE,
        Mood::Busy => BLUE,
        Mood::Idle => GREEN,
    };
    let row = top + title_size + 9.0;
    // The dot beats while the agent works.
    let beat = if busy {
        (time * 5.0).sin() * 0.5 + 0.5
    } else {
        0.0
    };
    let dot = Point::new(left + 4.0, row + 7.0);
    frame.fill(
        &Path::circle(dot, 3.2 + 2.5 * beat),
        status_color.scale_alpha(0.25 * fade),
    );
    frame.fill(&Path::circle(dot, 3.2), status_color.scale_alpha(fade));
    frame.fill_text(canvas::Text {
        content: state.clone(),
        position: Point::new(left + 14.0, row),
        color: mix(status_color, TEXT, 0.25).scale_alpha(fade),
        size: SMALL_TEXT.into(),
        shaping: iced::widget::text::Shaping::Advanced,
        ..canvas::Text::default()
    });
    if !node.info.is_empty() {
        let after = left + 14.0 + measure(state, SMALL_TEXT, iced::Font::DEFAULT);
        frame.fill_text(canvas::Text {
            content: format!(" · {}", node.info),
            position: Point::new(after, row),
            color: MUTED.scale_alpha(fade),
            size: SMALL_TEXT.into(),
            shaping: iced::widget::text::Shaping::Advanced,
            ..canvas::Text::default()
        });
    }
}

/// The ring of dots round a node of this radius.
fn orbit_of(radius: f32, is_chief: bool) -> f32 {
    radius + if is_chief { 11.0 } else { 9.0 }
}

/// The room between a node's orbit and its name.
fn label_gap(is_chief: bool) -> f32 {
    if is_chief { 20.0 } else { 16.0 }
}

/// A worker is born. `p` goes from 0 to 1:
/// the orchestrator flashes, a spark runs down to the lead, the lead bursts,
/// and then `Sparks` flies the new worker into the board.
fn draw_birth(frame: &mut Frame, p: f32, chief: Point, lead: Point, down: [Point; 4]) {
    // The first steps take 0.78 s of the 2.5 s; `Sparks` draws the rest.
    let part = |from: f32, to: f32| ((p * 2.5 - from) / (to - from)).clamp(0.0, 1.0);
    let glow = mix(VIOLET, Color::WHITE, 0.45);
    let ring = |frame: &mut Frame, center: Point, radius: f32, alpha: f32, width: f32| {
        frame.stroke(
            &Path::circle(center, radius),
            Stroke::default()
                .with_color(VIOLET.scale_alpha(alpha))
                .with_width(width),
        );
    };
    let comet = |frame: &mut Frame, curve: [Point; 4], t: f32| {
        for tail in (0..9).rev() {
            let at = t - tail as f32 * 0.035;
            if at < 0.0 {
                continue;
            }
            let dot = bezier(curve[0], curve[1], curve[2], curve[3], at);
            let fade = 1.0 - tail as f32 / 9.0;
            frame.fill(
                &Path::circle(dot, 1.5 + 4.5 * fade),
                VIOLET.scale_alpha(fade * fade * 0.9),
            );
        }
        let head = bezier(curve[0], curve[1], curve[2], curve[3], t);
        frame.fill(&Path::circle(head, 13.0), VIOLET.scale_alpha(0.22));
        frame.fill(&Path::circle(head, 4.0), glow);
    };

    // 1. The orchestrator sends it off.
    let send = part(0.0, 0.42);
    if send < 1.0 {
        ring(
            frame,
            chief,
            CHIEF_R + 4.0 + 22.0 * send,
            0.8 * (1.0 - send),
            2.0,
        );
    }
    // 2. A spark runs down to the lead.
    let run = part(0.03, 0.7);
    if run > 0.0 && run < 1.0 {
        comet(frame, down, run * run * (3.0 - 2.0 * run));
    }
    // 3. The lead bursts.
    let burst = part(0.64, 1.15);
    if burst > 0.0 && burst < 1.0 {
        let out = 1.0 - (1.0 - burst).powi(2);
        ring(
            frame,
            lead,
            LEAD_R + 3.0 + 26.0 * out,
            0.9 * (1.0 - burst),
            2.5,
        );
        ring(
            frame,
            lead,
            LEAD_R + 3.0 + 13.0 * out,
            0.5 * (1.0 - burst),
            1.5,
        );
        for spark in 0..10 {
            let angle = spark as f32 / 10.0 * std::f32::consts::TAU + 0.3;
            let reach = LEAD_R + 6.0 + 30.0 * out;
            let at = Point::new(lead.x + angle.cos() * reach, lead.y + angle.sin() * reach);
            frame.fill(
                &Path::circle(at, 2.4 * (1.0 - burst) + 0.6),
                glow.scale_alpha(1.0 - burst),
            );
        }
    }
}

/// A small ring of dots that goes round: "an agent is busy here".
pub struct Spinner {
    pub color: Color,
    pub live: bool,
}

impl canvas::Program<Message> for Spinner {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let center = Point::new(bounds.width / 2.0, bounds.height / 2.0);
        let reach = bounds.width.min(bounds.height) / 2.0 - 1.6;
        let phase = if self.live {
            (ambient::clock() * SPIN).fract()
        } else {
            0.0
        };
        for step in 0..8 {
            let turn = step as f32 / 8.0;
            let angle = turn * std::f32::consts::TAU;
            let at = Point::new(
                center.x + angle.cos() * reach,
                center.y + angle.sin() * reach,
            );
            let age = (phase * 3.0 - turn).rem_euclid(1.0);
            frame.fill(
                &Path::circle(at, 1.3),
                self.color.scale_alpha(0.2 + 0.8 * (1.0 - age)),
            );
        }
        vec![frame.into_geometry()]
    }
}

fn bezier(p0: Point, p1: Point, p2: Point, p3: Point, t: f32) -> Point {
    let u = 1.0 - t;
    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    Point::new(
        a * p0.x + b * p1.x + c * p2.x + d * p3.x,
        a * p0.y + b * p1.y + c * p2.y + d * p3.y,
    )
}

/// Seconds a celebration takes from start to end.
pub const CHEER: f32 = 1.6;

/// Seconds from `start` to `at`; nothing before it starts.
fn since(start: Instant, at: Instant) -> f32 {
    at.saturating_duration_since(start).as_secs_f32()
}

/// When a spark leaves and how long it takes. The canvas works out where
/// it is when it draws, so a flight needs no rebuild of the board (#366).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flight {
    /// When the spark leaves.
    pub start: Instant,
    /// Seconds it flies.
    pub fly: f32,
    /// Seconds the card then takes to open.
    pub open: f32,
}

impl Flight {
    /// How far the spark has flown and how far the card has opened at this
    /// moment, each from 0 to 1.
    pub fn at(&self, at: Instant) -> (f32, f32) {
        let t = since(self.start, at);
        (
            (t / self.fly).clamp(0.0, 1.0),
            ((t - self.fly) / self.open).clamp(0.0, 1.0),
        )
    }
}

/// One spark on its way to a card's place on the board.
pub struct Spark {
    pub from: Point,
    /// New workers dive from the board's top. Other cards hop between lanes.
    pub dive: bool,
    /// The card's place: its top-left corner and its width.
    pub slot: Rectangle,
    pub flight: Flight,
    pub color: Color,
}

/// How tall a flying card is: one line of title with the card's padding.
pub const FLY_H: f32 = 2.0 * sp::S12 + FLY_LINE;
pub const FLY_LINE: f32 = 20.0;
/// How far a flying card rises above its straight path at mid-flight.
const ARC: f32 = 18.0;
/// How much bigger a flying card is at mid-flight, as if lifted off.
const LIFT: f32 = 0.04;
/// The real card finishes opening on its own after the overlay fades.
const FADE_END: f32 = 0.6;
/// Width of the stage colour bar on the left of a flying card.
const BAR: f32 = 3.0;

/// Where the title of a flying card starts, from its left edge.
pub const FLY_TEXT_X: f32 = sp::S12 + BAR + sp::S4;

/// Room for the title of a flying card `width` wide.
pub fn fly_room(width: f32) -> f32 {
    (width - FLY_TEXT_X - sp::S12).max(0.0)
}

/// Slow, fast, slow: the card starts and lands gently.
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// A card on its way to another column: a compact copy of the card with
/// its title, drawn on top of the boards so the board is not rebuilt for
/// it (#471).
pub struct Hop {
    /// The card's old place.
    pub from: Rectangle,
    /// Its new place.
    pub to: Rectangle,
    pub flight: Flight,
    /// The colour of the stage it goes to.
    pub accent: Color,
    /// The title, already cut to one line when the flight started, so
    /// drawing a frame measures no text.
    pub title: Arc<str>,
}

/// Where a flying card is and how it looks in one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HopFrame {
    /// The card's box, lift included.
    pub card: Rectangle,
    /// 0 on the ground, 1 at the top of the flight.
    pub lift: f32,
    /// How much of the destination's colour it shows (0 to 1).
    pub accent: f32,
    /// How visible it is (0 to 1).
    pub alpha: f32,
}

impl HopFrame {
    fn title_alpha(self, above: impl Iterator<Item = Self>) -> f32 {
        let line = Rectangle {
            x: self.card.x + FLY_TEXT_X,
            y: self.card.center_y() - FLY_LINE / 2.0,
            width: fly_room(self.card.width),
            height: FLY_LINE,
        };
        above
            .filter(|other| line.intersects(&other.card))
            .fold(self.alpha, |alpha, other| alpha * (1.0 - other.alpha))
    }
}

impl Hop {
    /// The card at `fly` and `open` (see [`Flight::at`]); `None` before it
    /// leaves and once the real card has opened in its new place.
    pub fn frame(&self, fly: f32, open: f32) -> Option<HopFrame> {
        if fly <= 0.0 || open >= FADE_END {
            return None;
        }
        let at = ease(fly);
        let lift = (fly * std::f32::consts::PI).sin();
        let lerp = |a: f32, b: f32| a + (b - a) * at;
        let width = lerp(self.from.width, self.to.width);
        let center = Point::new(
            lerp(self.from.x, self.to.x) + width / 2.0,
            lerp(self.from.y, self.to.y) + FLY_H / 2.0 - ARC * lift,
        );
        let grow = 1.0 + LIFT * lift;
        let size = iced::Size::new(width * grow, FLY_H * grow);
        Some(HopFrame {
            card: Rectangle::new(
                Point::new(center.x - size.width / 2.0, center.y - size.height / 2.0),
                size,
            ),
            lift,
            accent: at,
            // Once landed it fades while the real card opens under it.
            alpha: 1.0 - ease(open / FADE_END),
        })
    }
}

/// A merged task celebrating in its place.
pub struct Cheer {
    /// The card's place.
    pub slot: Rectangle,
    /// When the celebration started.
    pub start: Instant,
    /// Seconds after `start` at which it stops, even if not done.
    pub end: f32,
    /// The team lead the finished work reports to.
    pub lead: Point,
}

impl Cheer {
    /// How far the celebration has come at this moment (0 to 1).
    pub fn at(&self, at: Instant) -> f32 {
        let t = since(self.start, at);
        if t >= self.end {
            1.0
        } else {
            (t / CHEER).min(1.0)
        }
    }

    /// The green spark that rises to the lead and its tail, when `leave`
    /// (0 to 1) of the way is done.
    fn dots(&self, leave: f32) -> Vec<Dot> {
        let center = self.slot.center();
        let bright = mix(GREEN, Color::WHITE, 0.45);
        let c1 = Point::new(center.x, center.y - 90.0);
        let c2 = Point::new(self.lead.x, self.lead.y + 120.0);
        let at = leave * leave * (3.0 - 2.0 * leave);
        let path = |t: f32| bezier(center, c1, c2, self.lead, t);
        let mut dots: Vec<Dot> = (1..14)
            .rev()
            .filter_map(|tail| {
                let behind = at - tail as f32 * 0.02;
                let fade = 1.0 - tail as f32 / 14.0;
                (behind >= 0.0).then(|| {
                    let color = GREEN.scale_alpha(fade * fade * 0.85);
                    (path(behind), 1.2 + 4.4 * fade, color)
                })
            })
            .collect();
        let head = path(at);
        dots.extend([
            (head, 18.0, GREEN.scale_alpha(0.12)),
            (head, 11.0, GREEN.scale_alpha(0.25)),
            (head, 5.0, bright),
            (head, 2.3, Color::WHITE),
        ]);
        dots
    }
}

/// Lies on top of the map and the boards. Draws the sparks that fly into the
/// boards and open up into cards, like a unit appearing in a game, and the
/// celebration when a task is merged.
///
/// It reads the clock when it draws and asks for its own frames, about 60 a
/// second, while something on it moves. So a flying card is drawn again
/// without a message: the board is not rebuilt or laid out for it.
pub struct Sparks {
    pub sparks: Vec<Spark>,
    pub hops: Vec<Hop>,
    pub cheers: Vec<Cheer>,
    /// The boxes of the cards on screen. A spark's trail passes under them:
    /// no dot of it is drawn over a card, so it never hides card text
    /// (#466). Measured when the board is built, not in every frame.
    pub cards: Vec<Rectangle>,
    pub zoom: f32,
    /// False when motion is reduced or the window is hidden: then it asks
    /// for no frames of its own.
    pub live: bool,
}

impl Sparks {
    /// When the next frame is due, if anything on it still moves: at once
    /// while something flies, or when the first spark that waits leaves.
    pub fn next_frame(&self, now: Instant) -> Option<Instant> {
        let sparks = self.sparks.iter().filter_map(|spark| {
            let (_, open) = spark.flight.at(now);
            (open < 1.0).then(|| spark.flight.start.max(now + ambient::GLIDE))
        });
        let hops = self.hops.iter().filter_map(|hop| {
            let (_, open) = hop.flight.at(now);
            (open < FADE_END).then(|| hop.flight.start.max(now + ambient::GLIDE))
        });
        let cheers = self
            .cheers
            .iter()
            .filter(|cheer| cheer.at(now) < 1.0)
            .map(|_| now + ambient::GLIDE);
        sparks.chain(hops).chain(cheers).min()
    }
}

impl canvas::Program<Message> for Sparks {
    type State = ();

    fn update(
        &self,
        _state: &mut (),
        event: &iced::Event,
        _bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        match event {
            iced::Event::Window(iced::window::Event::RedrawRequested(now)) if self.live => {
                self.next_frame(*now).map(canvas::Action::request_redraw_at)
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &(),
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        frame.scale(self.zoom);
        let now = Instant::now();
        for spark in &self.sparks {
            let (fly, open) = spark.flight.at(now);
            draw_spark(&mut frame, spark, fly, open, &self.cards);
        }
        let visible = |hop: &Hop| {
            let (fly, open) = hop.flight.at(now);
            hop.frame(fly, open)
        };
        for (i, hop) in self.hops.iter().enumerate() {
            if let Some(at) = visible(hop) {
                // iced paints all canvas text above all paths. Don't let
                // the lower title show through a card crossing over it.
                let title_alpha = at.title_alpha(self.hops[i + 1..].iter().filter_map(visible));
                draw_hop(&mut frame, hop, at, title_alpha);
            }
        }
        for cheer in &self.cheers {
            draw_cheer(&mut frame, cheer, cheer.at(now), &self.cards);
        }
        vec![frame.into_geometry()]
    }
}

/// Draws the first `length` pixels of a line through `points`.
fn trail(points: &[Point], length: f32) -> Path {
    Path::new(|builder| {
        let mut left = length;
        let Some(first) = points.first() else {
            return;
        };
        builder.move_to(*first);
        for pair in points.windows(2) {
            let step = pair[0].distance(pair[1]);
            if step >= left {
                let k = if step > 0.0 { left / step } else { 0.0 };
                builder.line_to(Point::new(
                    pair[0].x + (pair[1].x - pair[0].x) * k,
                    pair[0].y + (pair[1].y - pair[0].y) * k,
                ));
                return;
            }
            builder.line_to(pair[1]);
            left -= step;
        }
    })
}

/// One round dot of a moving trail: where it is, how big, what colour.
type Dot = (Point, f32, Color);

/// Whether a dot of radius `r` at `at` stays off every card. A merged
/// card's own place is a gap, not a card, so it celebrates there.
fn clear_of(cards: &[Rectangle], at: Point, r: f32) -> bool {
    cards.iter().all(|card| {
        let near = Point::new(
            at.x.clamp(card.x, card.x + card.width),
            at.y.clamp(card.y, card.y + card.height),
        );
        near.distance(at) >= r
    })
}

/// Draws the dots that are clear of the cards: the trail seems to pass
/// under a card and come out on its other side (#466).
fn fill_dots(frame: &mut Frame, dots: &[Dot], cards: &[Rectangle]) {
    for &(at, r, color) in dots {
        if clear_of(cards, at, r) {
            frame.fill(&Path::circle(at, r), color);
        }
    }
}

/// Half of a rounded box's outline: from the middle of the top edge round
/// one side to the middle of the bottom edge. `side` is 1 for the right
/// half and -1 for the left.
fn half_outline(slot: Rectangle, side: f32) -> Vec<Point> {
    let r = 12.0;
    let mid = slot.x + slot.width / 2.0;
    let edge = mid + side * slot.width / 2.0;
    let (top, bottom) = (slot.y, slot.y + slot.height);
    let mut points = vec![Point::new(mid, top), Point::new(edge - side * r, top)];
    for step in 1..=6 {
        let angle = step as f32 / 6.0 * std::f32::consts::FRAC_PI_2;
        points.push(Point::new(
            edge - side * r + side * r * angle.sin(),
            top + r - r * angle.cos(),
        ));
    }
    points.push(Point::new(edge, bottom - r));
    for step in 1..=6 {
        let angle = step as f32 / 6.0 * std::f32::consts::FRAC_PI_2;
        points.push(Point::new(
            edge - side * r + side * r * angle.cos(),
            bottom - r + r * angle.sin(),
        ));
    }
    points.push(Point::new(mid, bottom));
    points
}

/// Task done. A green line runs round the card from the top, a ring and a
/// check mark draw themselves, and then the finished work rises as a green
/// spark to its team lead.
fn draw_cheer(frame: &mut Frame, cheer: &Cheer, t: f32, cards: &[Rectangle]) {
    if t <= 0.0 || t >= 1.0 {
        return;
    }
    let part = |from: f32, to: f32| ((t - from) / (to - from)).clamp(0.0, 1.0);
    let ease = |k: f32| 1.0 - (1.0 - k).powi(3);
    let slot = cheer.slot;
    let center = Point::new(slot.x + slot.width / 2.0, slot.y + slot.height / 2.0);
    let bright = mix(GREEN, Color::WHITE, 0.45);
    // Everything on the card fades while the spark leaves.
    let leave = part(0.7, 1.0);
    let seen = (1.0 - leave * 2.2).max(0.0);

    // 1. The card fills softly with green and its outline lights up.
    let around = ease(part(0.0, 0.3));
    let shape = Path::rounded_rectangle(
        Point::new(slot.x, slot.y),
        iced::Size::new(slot.width, slot.height),
        12.0.into(),
    );
    frame.fill(
        &shape,
        mix(BG, GREEN, 0.16).scale_alpha(0.92 * around * seen),
    );
    let reach = (slot.width + slot.height) * around;
    for side in [1.0, -1.0] {
        let line = trail(&half_outline(slot, side), reach);
        frame.stroke(
            &line,
            Stroke::default()
                .with_color(GREEN.scale_alpha(0.25 * seen))
                .with_width(6.0)
                .with_line_cap(canvas::LineCap::Round),
        );
        frame.stroke(
            &line,
            Stroke::default()
                .with_color(bright.scale_alpha(seen))
                .with_width(2.0)
                .with_line_cap(canvas::LineCap::Round),
        );
    }

    // 2. A ring draws itself, then the check mark inside it.
    let ring = ease(part(0.16, 0.46));
    if ring > 0.0 && seen > 0.0 {
        frame.fill(
            &Path::circle(center, 30.0),
            GREEN.scale_alpha(0.10 * ring * seen),
        );
        let circle = Path::new(|builder| {
            builder.arc(canvas::path::Arc {
                center,
                radius: 22.0,
                start_angle: iced::Radians(-std::f32::consts::FRAC_PI_2),
                end_angle: iced::Radians(
                    -std::f32::consts::FRAC_PI_2 + ring * std::f32::consts::TAU,
                ),
            });
        });
        frame.stroke(
            &circle,
            Stroke::default()
                .with_color(bright.scale_alpha(seen))
                .with_width(3.0)
                .with_line_cap(canvas::LineCap::Round),
        );
    }
    let tick = ease(part(0.4, 0.6));
    if tick > 0.0 && seen > 0.0 {
        let mark = [
            Point::new(center.x - 9.5, center.y + 0.5),
            Point::new(center.x - 3.0, center.y + 7.5),
            Point::new(center.x + 10.5, center.y - 7.0),
        ];
        frame.stroke(
            &trail(&mark, 30.0 * tick),
            Stroke::default()
                .with_color(Color::WHITE.scale_alpha(seen))
                .with_width(3.5)
                .with_line_cap(canvas::LineCap::Round)
                .with_line_join(canvas::LineJoin::Round),
        );
    }
    // A few small stars twinkle once the check is there.
    let twinkle = part(0.5, 0.78);
    if twinkle > 0.0 && twinkle < 1.0 {
        let size = (twinkle * std::f32::consts::PI).sin();
        for (dx, dy, big) in [
            (-0.34, -0.26, 6.0),
            (0.36, -0.2, 4.5),
            (0.3, 0.28, 5.5),
            (-0.3, 0.26, 4.0),
        ] {
            let at = Point::new(center.x + dx * slot.width, center.y + dy * slot.height);
            let arm = big * size;
            let star = Path::new(|builder| {
                builder.move_to(Point::new(at.x, at.y - arm));
                builder.quadratic_curve_to(at, Point::new(at.x + arm, at.y));
                builder.quadratic_curve_to(at, Point::new(at.x, at.y + arm));
                builder.quadratic_curve_to(at, Point::new(at.x - arm, at.y));
                builder.quadratic_curve_to(at, Point::new(at.x, at.y - arm));
            });
            frame.fill(&star, bright.scale_alpha(size));
        }
    }

    // 3. The finished work rises to its team lead as a green spark.
    if leave > 0.0 {
        fill_dots(frame, &cheer.dots(leave), cards);
        // The lead lights up as it arrives.
        let arrive = part(0.9, 1.0);
        if arrive > 0.0 {
            frame.stroke(
                &Path::circle(cheer.lead, LEAD_R + 6.0 + 18.0 * arrive),
                Stroke::default()
                    .with_color(GREEN.scale_alpha(0.9 * (1.0 - arrive * 0.5)))
                    .with_width(2.5),
            );
        }
    }
}

impl Spark {
    fn target(&self) -> Point {
        Point::new(self.slot.center_x(), self.slot.y + 6.0)
    }

    /// The spark and its tail when `fly` (0 to 1) of the way is done.
    fn dots(&self, fly: f32) -> Vec<Dot> {
        let bright = mix(self.color, Color::WHITE, 0.55);
        // Slow at the start, fast at the end, like something falling.
        let at = fly * (0.35 + 0.65 * fly);
        let mut dots: Vec<Dot> = (1..14)
            .rev()
            .filter_map(|tail| {
                let behind = at - tail as f32 * 0.022;
                let fade = 1.0 - tail as f32 / 14.0;
                (behind >= 0.0).then(|| {
                    let color = self.color.scale_alpha(fade * fade * 0.85);
                    (self.position(behind), 1.2 + 4.6 * fade, color)
                })
            })
            .collect();
        let head = self.position(at);
        dots.extend([
            (head, 20.0, self.color.scale_alpha(0.10)),
            (head, 12.0, self.color.scale_alpha(0.22)),
            (head, 5.5, bright),
            (head, 2.5, Color::WHITE),
        ]);
        dots
    }

    fn position(&self, progress: f32) -> Point {
        let target = self.target();
        let (leave, arrive) = if self.dive {
            (40.0, 44.0)
        } else {
            (-54.0, 70.0)
        };
        bezier(
            self.from,
            Point::new(self.from.x, self.from.y + leave),
            Point::new(target.x, target.y - arrive),
            target,
            progress.clamp(0.0, 1.0),
        )
    }
}

/// A soft shadow under a rounded box, made of a few widening layers since
/// a canvas has no blur. Follows the card's shadow token, raised by `lift`.
fn soft_shadow(frame: &mut Frame, card: Rectangle, lift: f32, alpha: f32) {
    let shadow = SHADOW_CARD;
    let blur = shadow.blur_radius + 10.0 * lift;
    let drop = shadow.offset.y + 6.0 * lift;
    let strength = shadow.color.a + 0.12 * lift;
    const LAYERS: usize = 4;
    for layer in 1..=LAYERS {
        let spread = blur * layer as f32 / LAYERS as f32;
        let shape = Path::rounded_rectangle(
            Point::new(card.x - spread / 2.0, card.y + drop - spread / 2.0),
            iced::Size::new(card.width + spread, card.height + spread),
            (radius::LG + spread / 2.0).into(),
        );
        frame.fill(
            &shape,
            shadow
                .color
                .scale_alpha(alpha * strength / shadow.color.a / LAYERS as f32),
        );
    }
}

/// A flying card: the card's surface, outline, corners and shadow, a bar
/// in the colour of the stage it goes to, and its title on one line.
fn draw_hop(frame: &mut Frame, hop: &Hop, at: HopFrame, title_alpha: f32) {
    let HopFrame {
        card,
        lift,
        accent,
        alpha,
    } = at;
    if alpha <= 0.0 {
        return;
    }
    soft_shadow(frame, card, lift, alpha);
    let shape = Path::rounded_rectangle(card.position(), card.size(), radius::LG.into());
    frame.fill(
        &shape,
        mix(TASK, hop.accent, 0.08 * accent).scale_alpha(alpha),
    );
    frame.stroke(
        &shape,
        Stroke::default()
            .with_color(mix(TASK_LINE, hop.accent, 0.2 + 0.35 * accent).scale_alpha(alpha))
            .with_width(sp::HAIR),
    );
    let bar = Path::rounded_rectangle(
        Point::new(card.x + sp::S8, card.y + sp::S12),
        iced::Size::new(BAR, card.height - 2.0 * sp::S12),
        radius::XS.into(),
    );
    frame.fill(&bar, hop.accent.scale_alpha(alpha * (0.45 + 0.55 * accent)));
    if title_alpha <= 0.0 {
        return;
    }
    // Same size every frame, so the renderer keeps the shaped text.
    frame.fill_text(canvas::Text {
        content: hop.title.to_string(),
        position: Point::new(card.x + FLY_TEXT_X, card.center_y()),
        color: TEXT.scale_alpha(title_alpha),
        size: text_size::BODY.into(),
        font: semibold(),
        align_y: iced::alignment::Vertical::Center,
        ..canvas::Text::default()
    });
}

fn draw_spark(frame: &mut Frame, spark: &Spark, fly: f32, open: f32, cards: &[Rectangle]) {
    let slot = spark.slot;
    let target = spark.target();
    let color = spark.color;
    let bright = mix(color, Color::WHITE, 0.55);
    if fly > 0.0 && open <= 0.0 {
        fill_dots(frame, &spark.dots(fly), cards);
    }
    if open > 0.0 && open < 1.0 {
        let left = 1.0 - open;
        // First the spark stretches sideways into a bar, then the bar
        // opens downward into the card.
        // The board grows the real card in its own time, so the bar is
        // left out while it would lie over a card still there (#466).
        let wide = 1.0 - (1.0 - (open / 0.3).min(1.0)).powi(3);
        let half = (slot.width / 2.0 * wide).max(4.0);
        let depth = (open * slot.height).max(5.0);
        let bar = Rectangle::new(
            Point::new(target.x - half - 2.0, slot.y - 2.0),
            iced::Size::new(half * 2.0 + 4.0, depth + 4.0),
        );
        if !cards.iter().any(|card| card.intersects(&bar)) {
            let shape = Path::rounded_rectangle(
                Point::new(target.x - half, slot.y),
                iced::Size::new(half * 2.0, depth),
                12.0.into(),
            );
            frame.fill(&shape, color.scale_alpha(0.16 * left));
            frame.stroke(
                &shape,
                Stroke::default()
                    .with_color(bright.scale_alpha(left))
                    .with_width(1.0 + 2.0 * left),
            );
            // The bright edge where the card is still opening.
            let edge = Path::line(
                Point::new(target.x - half + 8.0, slot.y + depth),
                Point::new(target.x + half - 8.0, slot.y + depth),
            );
            frame.stroke(
                &edge,
                Stroke::default()
                    .with_color(Color::WHITE.scale_alpha(left * left))
                    .with_width(2.5)
                    .with_line_cap(canvas::LineCap::Round),
            );
        }
        // The spark itself melts into the card.
        let melt = Color::WHITE.scale_alpha(1.0 - wide);
        fill_dots(frame, &[(target, 5.5 * (1.0 - wide) + 0.1, melt)], cards);
        // Bits fly off where it hit, under the cards next to it.
        let out = 1.0 - left.powi(3);
        let bits: Vec<Dot> = (0..14)
            .map(|bit| {
                let angle = bit as f32 / 14.0 * std::f32::consts::TAU + 0.4;
                let reach = 8.0 + (40.0 + 26.0 * (bit % 3) as f32) * out;
                let at = Point::new(
                    target.x + angle.cos() * reach * 1.6,
                    target.y + 10.0 + angle.sin() * reach * 0.7,
                );
                (at, 2.6 * left + 0.4, bright.scale_alpha(left))
            })
            .collect();
        fill_dots(frame, &bits, cards);
        // A ring that spreads out from the hit, while it is off the cards.
        let ring = 8.0 + 60.0 * out;
        if clear_of(cards, target, ring + 1.0) {
            frame.stroke(
                &Path::circle(target, ring),
                Stroke::default()
                    .with_color(color.scale_alpha(0.5 * left * left))
                    .with_width(2.0),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn spark(flight: Flight) -> Spark {
        Spark {
            from: Point::ORIGIN,
            dive: false,
            slot: Rectangle::new(Point::new(0.0, 100.0), iced::Size::new(200.0, 80.0)),
            flight,
            color: VIOLET,
        }
    }

    fn after(start: Instant, seconds: f32) -> Instant {
        start + Duration::from_secs_f32(seconds)
    }

    #[test]
    fn a_new_worker_leaves_the_board_edge_immediately() {
        let mut worker = spark(Flight {
            start: Instant::now(),
            fly: 0.35,
            open: 0.5,
        });
        worker.dive = true;
        worker.from = Point::new(420.0, 0.0);
        assert_eq!(worker.position(0.0), worker.from);
        assert!(worker.position(0.1).y > 0.0);
        assert_eq!(worker.position(1.0), Point::new(100.0, 106.0));
    }

    #[test]
    fn a_spark_works_out_where_it_is_when_drawn() {
        let start = Instant::now();
        let flight = Flight {
            start: after(start, 0.3),
            fly: 0.35,
            open: 0.5,
        };
        // Not gone yet while the card shrinks.
        assert_eq!(flight.at(start), (0.0, 0.0));
        let (fly, open) = flight.at(after(start, 0.3 + 0.175));
        assert!((fly - 0.5).abs() < 0.01 && open == 0.0);
        let (fly, open) = flight.at(after(start, 0.3 + 0.35 + 0.25));
        assert!(fly == 1.0 && (open - 0.5).abs() < 0.01);
        assert_eq!(flight.at(after(start, 2.0)), (1.0, 1.0));
    }

    #[test]
    fn sparks_ask_for_frames_only_while_something_moves() {
        let start = Instant::now();
        let flight = Flight {
            start: after(start, 0.3),
            fly: 0.35,
            open: 0.5,
        };
        let sparks = Sparks {
            sparks: vec![spark(flight)],
            hops: Vec::new(),
            cheers: Vec::new(),
            cards: Vec::new(),
            zoom: 1.0,
            live: true,
        };
        // While the card still shrinks, the next frame is when it leaves.
        assert_eq!(sparks.next_frame(start), Some(flight.start));
        // In flight: about 60 frames a second.
        let flying = after(start, 0.5);
        assert_eq!(sparks.next_frame(flying), Some(flying + ambient::GLIDE));
        // Landed and opened: no more frames.
        assert_eq!(sparks.next_frame(after(start, 1.2)), None);
        let empty = Sparks {
            sparks: Vec::new(),
            hops: Vec::new(),
            cheers: Vec::new(),
            cards: Vec::new(),
            zoom: 1.0,
            live: true,
        };
        assert_eq!(empty.next_frame(start), None);
    }

    #[test]
    fn a_celebration_stops_at_its_end() {
        let start = Instant::now();
        let cheer = |end| Cheer {
            slot: Rectangle::new(Point::ORIGIN, iced::Size::new(200.0, 80.0)),
            start,
            end,
            lead: Point::ORIGIN,
        };
        let merged = cheer(CHEER);
        assert!((merged.at(after(start, 0.8)) - 0.5).abs() < 0.01);
        assert_eq!(merged.at(after(start, 2.0)), 1.0);
        // An ended card stops celebrating when it starts to travel.
        let ended = cheer(1.1);
        assert!(ended.at(after(start, 1.0)) < 1.0);
        assert_eq!(ended.at(after(start, 1.15)), 1.0);
        let sparks = Sparks {
            sparks: Vec::new(),
            hops: Vec::new(),
            cheers: vec![ended],
            cards: Vec::new(),
            zoom: 1.0,
            live: true,
        };
        assert!(sparks.next_frame(after(start, 0.5)).is_some());
        assert_eq!(sparks.next_frame(after(start, 1.2)), None);
    }

    /// #466: a trail passes under the cards. At every moment of its way, no
    /// dot that is drawn touches a card other than its own, checked on the
    /// dot's outline, not with the code that hides it.
    #[test]
    fn no_trail_dot_is_drawn_over_a_card() {
        // Three columns of three cards, as on a board.
        let size = iced::Size::new(260.0, 120.0);
        let cards: Vec<Rectangle> = (0..3)
            .flat_map(|column| {
                (0..3).map(move |row| {
                    let x = 12.0 + column as f32 * 296.0;
                    Rectangle::new(Point::new(x, 60.0 + row as f32 * 130.0), size)
                })
            })
            .collect();
        // As in the issue: a finished task in the middle column rises to its
        // lead, above the right column, across the card above it.
        let cheer = Cheer {
            slot: cards[4],
            start: Instant::now(),
            end: CHEER,
            lead: Point::new(700.0, 0.0),
        };
        // A new worker dives from the board's top into the first column.
        let mut dive = spark(Flight {
            start: Instant::now(),
            fly: 0.35,
            open: 0.5,
        });
        dive.dive = true;
        dive.from = Point::new(450.0, 0.0);
        dive.slot = cards[0];
        // The merged card's place is a gap on the board, not a card.
        let around: Vec<Rectangle> = cards.iter().copied().filter(|c| *c != cheer.slot).collect();
        let over = |board: &[Rectangle], (at, r, _): Dot| {
            let outline = (0..32).map(|k| {
                let angle = k as f32 / 32.0 * std::f32::consts::TAU;
                Point::new(at.x + r * angle.cos(), at.y + r * angle.sin())
            });
            let points: Vec<Point> = outline.chain([at]).collect();
            board
                .iter()
                .any(|card| points.iter().any(|p| card.contains(*p)))
        };
        let (mut drawn, mut hidden) = (0, 0);
        for step in 1..=60 {
            let t = step as f32 / 60.0;
            for (board, dots) in [(&around, cheer.dots(t)), (&cards, dive.dots(t))] {
                for dot in dots {
                    if clear_of(board, dot.0, dot.1) {
                        drawn += 1;
                        assert!(!over(board, dot), "a dot at {:?} covers a card", dot.0);
                    } else {
                        hidden += 1;
                    }
                }
            }
        }
        // The trail did cross a card, and still shows in the gaps.
        assert!(
            hidden > 0 && drawn > hidden,
            "{drawn} drawn, {hidden} hidden"
        );
        // With no cards on the way, nothing is hidden.
        let free = cheer.dots(0.5);
        assert!(free.iter().all(|d| clear_of(&[], d.0, d.1)));
    }

    fn hop(flight: Flight) -> Hop {
        Hop {
            from: Rectangle::new(Point::new(10.0, 100.0), iced::Size::new(200.0, 151.0)),
            to: Rectangle::new(Point::new(400.0, 300.0), iced::Size::new(240.0, 151.0)),
            flight,
            accent: GREEN,
            title: "Cache the product images".into(),
        }
    }

    #[test]
    fn the_easing_starts_and_lands_gently() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert!((ease(0.5) - 0.5).abs() < 1e-6);
        // Symmetric, always moving forward, and slow at both ends.
        let mut last = 0.0;
        for step in 1..=100 {
            let t = step as f32 / 100.0;
            assert!(ease(t) >= last);
            assert!((ease(t) + ease(1.0 - t) - 1.0).abs() < 1e-5);
            last = ease(t);
        }
        assert!(ease(0.1) < 0.1 && ease(0.9) > 0.9);
    }

    #[test]
    fn a_flying_card_goes_from_its_old_place_to_its_new_one() {
        let hop = hop(Flight {
            start: Instant::now(),
            fly: 0.35,
            open: 0.5,
        });
        // Not drawn before it leaves: the card in the old lane shows it.
        assert_eq!(hop.frame(0.0, 0.0), None);
        // Leaves from the top of its old place, the compact size, no lift.
        let first = hop.frame(1e-4, 0.0).unwrap();
        assert!((first.card.x - hop.from.x).abs() < 0.1);
        assert!((first.card.y - hop.from.y).abs() < 0.1);
        assert!((first.card.height - FLY_H).abs() < 0.1);
        assert!(first.accent < 0.01 && first.alpha == 1.0);
        // Mid-flight: half way, lifted above the straight line and a little
        // bigger, with a stronger shadow.
        let mid = hop.frame(0.5, 0.0).unwrap();
        assert!((mid.lift - 1.0).abs() < 1e-5);
        assert!((mid.accent - 0.5).abs() < 1e-5);
        let straight = (hop.from.y + hop.to.y) / 2.0 + FLY_H / 2.0;
        assert!((mid.card.center_y() - (straight - ARC)).abs() < 0.1);
        assert!((mid.card.height - FLY_H * (1.0 + LIFT)).abs() < 0.1);
        assert!((mid.card.width - 220.0 * (1.0 + LIFT)).abs() < 0.1);
        // Landed: exactly on the new place, in the new stage's colour.
        let landed = hop.frame(1.0, 0.0).unwrap();
        assert!((landed.card.x - hop.to.x).abs() < 0.1);
        assert!((landed.card.y - hop.to.y).abs() < 0.1);
        assert!((landed.card.width - hop.to.width).abs() < 0.1);
        assert!(landed.lift.abs() < 1e-5 && landed.accent == 1.0);
        // Then it fades while the real card opens, and is gone.
        let fading = hop.frame(1.0, 0.3).unwrap();
        assert!(fading.alpha > 0.0 && fading.alpha < 1.0);
        assert_eq!(hop.frame(1.0, 0.6), None);
    }

    #[test]
    fn a_flying_card_asks_for_frames_only_while_it_moves() {
        let start = Instant::now();
        let flight = Flight {
            start: after(start, 0.3),
            fly: 0.35,
            open: 0.5,
        };
        let sparks = Sparks {
            sparks: Vec::new(),
            hops: vec![hop(flight)],
            cheers: Vec::new(),
            cards: Vec::new(),
            zoom: 1.0,
            live: true,
        };
        assert_eq!(sparks.next_frame(start), Some(flight.start));
        let flying = after(start, 0.5);
        assert_eq!(sparks.next_frame(flying), Some(flying + ambient::GLIDE));
        // The overlay fades by 0.95s, the real card opens until 1.15s.
        assert!(sparks.next_frame(after(start, 0.94)).is_some());
        assert_eq!(sparks.next_frame(after(start, 0.96)), None);

        let mut pair = sparks;
        pair.hops.push(hop(Flight {
            start: after(start, 0.8),
            ..flight
        }));
        let later = after(start, 1.0);
        assert_eq!(pair.next_frame(later), Some(later + ambient::GLIDE));
        assert_eq!(pair.next_frame(after(start, 1.46)), None);
    }

    #[test]
    fn only_the_front_title_shows_when_flights_cross() {
        let flight = hop(Flight {
            start: Instant::now(),
            fly: 0.35,
            open: 0.5,
        });
        let back = flight.frame(0.5, 0.0).unwrap();
        let apart = flight.frame(1.0, 0.0).unwrap();
        assert_eq!(back.title_alpha([apart].into_iter()), 1.0);
        assert_eq!(back.title_alpha([back].into_iter()), 0.0);
        let fading = HopFrame { alpha: 0.3, ..back };
        assert_eq!(back.title_alpha([fading].into_iter()), 0.7);
    }
}

#[cfg(test)]
mod framing_tests {
    use super::*;

    fn node(id: u64, title: &str, state: &str, info: &str) -> Node {
        Node {
            id,
            x: 0.0,
            title: title.to_owned(),
            state: (state.to_owned(), Mood::NeedsUser),
            info: info.to_owned(),
            mark: None,
            mood: Mood::Idle,
            selected: false,
            dim: false,
            repo: None,
            moons: Vec::new(),
        }
    }

    /// The demo team with its longest words: every lead needs you.
    fn demo_team() -> (Node, Vec<Node>) {
        let chief = node(0, "Orchestrator", "needs you", "Fable 5.2");
        let leads = vec![
            node(1, "web", "needs you", "11 tasks"),
            node(2, "api", "needs you", "6 tasks"),
            node(3, "mobile", "needs you", "5 tasks"),
        ];
        (chief, leads)
    }

    /// The strip's width in a window this wide, with the project list
    /// (232 px), the chat (372 px) and their two grips (7 px each) open.
    fn strip_width(window: f32) -> f32 {
        window - 232.0 - 372.0 - 2.0 * 7.0
    }

    /// Asserts every node and its words lie inside the drawing and that no
    /// two leads overlap.
    fn assert_inside(framing: &Framing, chief: &Node, leads: &[Node], what: &str) {
        let room = framing.size.width / framing.scale;
        let (left, right) = reach(chief, true);
        assert!(
            framing.chief_x - left >= -0.01 && framing.chief_x + right <= room + 0.01,
            "{what}: the orchestrator runs off the strip"
        );
        let mut end = 0.0;
        for (lead, x) in leads.iter().zip(&framing.lead_xs) {
            let (left, right) = reach(lead, false);
            assert!(x - left >= end - 0.01, "{what}: {} overlaps", lead.title);
            assert!(x + right <= room + 0.01, "{what}: {} runs off", lead.title);
            end = x + right;
        }
        assert!(
            framing.size.height <= STRIP_MAX_H + 0.01,
            "{what}: too tall"
        );
        assert!(framing.scale >= MIN_SCALE, "{what}: text too small");
        assert!(SMALL_TEXT * framing.scale >= MIN_TEXT - 0.01);
    }

    #[test]
    fn the_strip_shows_the_whole_team_readably_at_common_window_sizes() {
        let (chief, leads) = demo_team();
        for (window, height) in [(1280.0, 800.0), (1440.0, 900.0), (1920.0, 1080.0)] {
            let width = strip_width(window);
            let framing = frame(width, Some(&chief), &leads);
            let what = format!("{window}x{height}, strip {width}");
            assert_inside(&framing, &chief, &leads, &what);
            assert!(
                framing.size.width <= width + 0.01,
                "{what}: the strip scrolls ({} wide)",
                framing.size.width
            );
            assert_eq!(framing.lead_xs.len(), 3);
        }
    }

    #[test]
    fn a_narrow_strip_scrolls_instead_of_shrinking_the_text() {
        let (chief, leads) = demo_team();
        let framing = frame(240.0, Some(&chief), &leads);
        assert_eq!(framing.scale, MIN_SCALE);
        assert!(
            framing.size.width > 240.0,
            "the drawing is wider: it scrolls"
        );
        assert_inside(&framing, &chief, &leads, "240 px");
    }

    #[test]
    fn a_wide_strip_spreads_the_leads_and_stays_short() {
        let (chief, leads) = demo_team();
        let framing = frame(3000.0, Some(&chief), &leads);
        assert_inside(&framing, &chief, &leads, "3000 px");
        assert!((framing.size.width - 3000.0).abs() < 0.5, "fills the strip");
        // The spare room is shared out: the leads stand far apart.
        let first = framing.lead_xs[0];
        let last = framing.lead_xs[2];
        assert!(last - first > 1500.0 / framing.scale);
        // The orchestrator stands in the middle.
        assert!((framing.chief_x * framing.scale - 1500.0).abs() < 1.0);
    }

    #[test]
    fn one_lead_reframes_when_its_name_changes_at_the_same_width() {
        let (chief, mut leads) = demo_team();
        leads.truncate(1);
        let first = frame(400.0, Some(&chief), &leads);
        assert_inside(&first, &chief, &leads, "one lead");
        assert!(first.size.width <= 400.01);
        leads[0].title = "long-repository-name-".repeat(6);
        let renamed = frame(400.0, Some(&chief), &leads);
        assert_inside(&renamed, &chief, &leads, "renamed lead");
        assert!(renamed.size.width > 400.0);
    }

    #[test]
    fn many_leads_keep_readable_text() {
        let chief = node(0, "Orchestrator", "working", "Fable 5.2");
        let leads: Vec<Node> = (1..=8)
            .map(|n| node(n, &format!("repo-{n}"), "working", "12 tasks"))
            .collect();
        let framing = frame(strip_width(1440.0), Some(&chief), &leads);
        assert_inside(&framing, &chief, &leads, "eight leads");
    }

    #[test]
    fn framing_places_the_nodes_and_sets_the_scale() {
        let (chief, leads) = demo_team();
        let mut view = MapView {
            viewport: 0.0,
            chief: Some(chief),
            leads,
            flows: Vec::new(),
            idle: None,
            zoom: 1.0,
        };
        let size = view.frame(800.0);
        let framing = frame(800.0, view.chief.as_ref(), &view.leads);
        assert_eq!(size, framing.size);
        assert_eq!(view.zoom, framing.scale);
        assert_eq!(view.chief.as_ref().map(|c| c.x), Some(framing.chief_x));
        let xs: Vec<f32> = view.leads.iter().map(|l| l.x).collect();
        assert_eq!(xs, framing.lead_xs);
    }
}
