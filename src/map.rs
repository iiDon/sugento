//! The map at the top: the orchestrator, a line down to each repo's lead,
//! and dots that travel along a line when work goes down or a report comes up.
//! When a lead starts a worker, a spark runs down the line, the lead flashes,
//! and the spark drops onto the board where the new card appears.

use iced::widget::canvas::{self, Frame, Path, Stroke};
use iced::{Color, Point, Rectangle, Renderer, Theme, mouse};

use crate::Message;
use crate::model::AgentId;
use crate::style::{BG, BLUE, GREEN, LINE, MUTED, ORANGE, TEXT, VIOLET, bold, mix};

pub const HEIGHT: f32 = 214.0;
const CHIEF_Y: f32 = 48.0;
pub const LEAD_Y: f32 = 150.0;
const CHIEF_R: f32 = 28.0;
pub const LEAD_R: f32 = 18.0;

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
    pub subtitle: String,
    pub mood: Mood,
    pub selected: bool,
    /// Drawn fainter: the repo's board is not on screen right now.
    pub dim: bool,
    /// Where this lead's board starts below the map: new workers drop there.
    pub drop_x: f32,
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
    pub chief: Option<Node>,
    pub leads: Vec<Node>,
    pub flows: Vec<Flow>,
    /// Seconds since the app started, for motion that never repeats.
    pub time: f32,
    /// Everything is drawn this many times bigger.
    pub zoom: f32,
}

impl MapView {
    fn spots(&self) -> impl Iterator<Item = (&Node, Point, f32, bool)> {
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

    fn hit(&self, at: Point) -> Option<AgentId> {
        self.spots()
            .find(|(_, center, radius, _)| center.distance(at) <= radius + 6.0)
            .map(|(node, ..)| node.id)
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
        if let iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event {
            let at = cursor.position_in(bounds)?;
            let id = self.hit(Point::new(at.x / self.zoom, at.y / self.zoom))?;
            return Some(canvas::Action::publish(Message::SelectAgent(id)).and_capture());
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
        let mut frame = Frame::new(renderer, bounds.size());
        frame.scale(self.zoom);
        if let Some(chief) = &self.chief {
            let center = Point::new(chief.x, CHIEF_Y);
            let from = Point::new(chief.x, CHIEF_Y + CHIEF_R);
            for (lead, flow) in self.leads.iter().zip(&self.flows) {
                let to = Point::new(lead.x, LEAD_Y - LEAD_R);
                // Leaves the orchestrator going straight down and arrives at
                // the lead going straight down, like a tidy org chart.
                let c1 = Point::new(from.x, from.y + 46.0);
                let c2 = Point::new(to.x, to.y - 48.0);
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
                // The short line from the lead down to its board.
                let down_from = Point::new(lead.x, LEAD_Y + LEAD_R);
                let down_to = Point::new(lead.drop_x, HEIGHT);
                let d1 = Point::new(down_from.x, down_from.y + 22.0);
                let d2 = Point::new(down_to.x, down_to.y - 24.0);
                if !lead.dim {
                    let drop = Path::new(|builder| {
                        builder.move_to(down_from);
                        builder.bezier_curve_to(d1, d2, down_to);
                    });
                    frame.stroke(&drop, Stroke::default().with_color(LINE).with_width(2.0));
                    // The plug where the line enters the board's frame.
                    frame.fill(&Path::circle(down_to, 5.0), LINE);
                    frame.fill(&Path::circle(down_to, 2.5), mix(LINE, VIOLET, 0.6));
                }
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
                    draw_birth(&mut frame, birth, center, lead_center, [from, c1, c2, to]);
                }
            }
        }
        for (node, center, radius, is_chief) in self.spots() {
            draw_node(&mut frame, node, center, radius, is_chief, self.time);
        }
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
            .and_then(|at| self.hit(at))
            .is_some();
        if over {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }
}

/// A soft glow: rings that get fainter the further out they are.
fn halo(frame: &mut Frame, center: Point, radius: f32, color: Color, strength: f32) {
    for ring in 0..6 {
        let out = ring as f32;
        frame.fill(
            &Path::circle(center, radius + 4.0 + out * 4.5),
            color.scale_alpha(strength * (0.085 - out * 0.013)),
        );
    }
}

/// A fill that goes from a light top-left to a dark bottom-right, so a node
/// looks like a lit sphere instead of a flat disc.
fn sphere(center: Point, radius: f32, accent: Color, fade: f32) -> canvas::Fill {
    let shade = canvas::gradient::Linear::new(
        Point::new(center.x - radius, center.y - radius),
        Point::new(center.x + radius, center.y + radius),
    )
    .add_stop(0.0, mix(BG, accent, 0.62).scale_alpha(fade))
    .add_stop(0.55, mix(BG, accent, 0.26).scale_alpha(fade))
    .add_stop(1.0, mix(BG, accent, 0.08).scale_alpha(fade));
    canvas::Fill {
        style: canvas::Style::Gradient(canvas::Gradient::Linear(shade)),
        ..canvas::Fill::default()
    }
}

fn arc(frame: &mut Frame, center: Point, radius: f32, start: f32, sweep: f32, color: Color) {
    let path = Path::new(|builder| {
        builder.arc(canvas::path::Arc {
            center,
            radius,
            start_angle: iced::Radians(start),
            end_angle: iced::Radians(start + sweep),
        });
    });
    frame.stroke(
        &path,
        Stroke::default()
            .with_color(color)
            .with_width(2.5)
            .with_line_cap(canvas::LineCap::Round),
    );
}

/// A six-sided shape with a point at the top.
fn hexagon(center: Point, radius: f32) -> Path {
    Path::new(|builder| {
        for corner in 0..6 {
            let angle = corner as f32 / 6.0 * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            let at = Point::new(
                center.x + angle.cos() * radius,
                center.y + angle.sin() * radius,
            );
            if corner == 0 {
                builder.move_to(at);
            } else {
                builder.line_to(at);
            }
        }
        builder.close();
    })
}

fn draw_node(
    frame: &mut Frame,
    node: &Node,
    center: Point,
    radius: f32,
    is_chief: bool,
    time: f32,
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
    let breath = (time * 1.6).sin() * 0.5 + 0.5;
    let orbit = radius + if is_chief { 11.0 } else { 9.0 };
    let spin = time * if busy { 2.6 } else { 0.5 };

    // Glow behind everything, stronger when picked or busy.
    let strength = fade
        * (0.75
            + 0.45 * breath
            + if node.selected { 0.9 } else { 0.0 }
            + if busy { 0.5 } else { 0.0 });
    halo(frame, center, radius, accent, strength);

    // A solid base first, so the lines never show through the node.
    if is_chief {
        frame.fill(&Path::circle(center, radius), BG);
        frame.fill(
            &Path::circle(center, radius),
            sphere(center, radius, accent, fade),
        );
        frame.stroke(
            &Path::circle(center, radius),
            Stroke::default()
                .with_color(accent.scale_alpha(fade))
                .with_width(2.0),
        );
        // A thin orbit with two arcs and a satellite that go round.
        frame.stroke(
            &Path::circle(center, orbit),
            Stroke::default()
                .with_color(accent.scale_alpha(0.16 * fade))
                .with_width(1.0),
        );
        arc(
            frame,
            center,
            orbit,
            spin,
            0.9,
            accent.scale_alpha(0.9 * fade),
        );
        arc(
            frame,
            center,
            orbit,
            spin + TAU / 2.0,
            0.9,
            accent.scale_alpha(0.45 * fade),
        );
        let moon = Point::new(
            center.x + (-spin * 0.7).cos() * (orbit + 7.0),
            center.y + (-spin * 0.7).sin() * (orbit + 7.0),
        );
        frame.fill(
            &Path::circle(moon, 2.6),
            mix(accent, Color::WHITE, 0.5).scale_alpha(fade),
        );
        // The Sugento mark inside: two points joined by an S-shaped route.
        let ink = Color::WHITE.scale_alpha(0.95 * fade);
        let (top, bottom) = (
            Point::new(center.x + 7.0, center.y - 10.0),
            Point::new(center.x - 7.0, center.y + 10.0),
        );
        let route = Path::new(|builder| {
            builder.move_to(top);
            builder.bezier_curve_to(
                Point::new(center.x - 16.0, center.y - 10.0),
                Point::new(center.x + 16.0, center.y + 10.0),
                bottom,
            );
        });
        frame.stroke(
            &route,
            Stroke::default()
                .with_color(ink)
                .with_width(2.6)
                .with_line_cap(canvas::LineCap::Round),
        );
        frame.fill(&Path::circle(top, 3.2), ink);
        frame.fill(&Path::circle(bottom, 3.2), ink);
    } else {
        let shape = hexagon(center, radius + 2.0);
        frame.fill(&shape, BG);
        frame.fill(&shape, sphere(center, radius + 2.0, accent, fade));
        frame.stroke(
            &shape,
            Stroke::default()
                .with_color(accent.scale_alpha(fade))
                .with_width(2.0)
                .with_line_join(canvas::LineJoin::Round),
        );
        frame.stroke(
            &hexagon(center, radius - 6.0),
            Stroke::default()
                .with_color(accent.scale_alpha(0.35 * fade))
                .with_width(1.0),
        );
        frame.fill(
            &Path::circle(center, 3.4 + breath),
            mix(accent, Color::WHITE, 0.45).scale_alpha(fade),
        );
        // One moon per task goes round the lead, coloured by its column.
        let count = node.moons.len().min(10);
        for (place, color) in node.moons.iter().take(count).enumerate() {
            let angle = spin * 0.8 + place as f32 / count as f32 * TAU;
            let at = Point::new(
                center.x + angle.cos() * orbit,
                center.y + angle.sin() * orbit,
            );
            frame.fill(&Path::circle(at, 4.4), color.scale_alpha(0.22 * fade));
            frame.fill(&Path::circle(at, 2.5), color.scale_alpha(fade));
        }
        if busy {
            arc(
                frame,
                center,
                orbit + 6.0,
                -spin,
                1.3,
                BLUE.scale_alpha(fade),
            );
        }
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

    let left = center.x + orbit + if is_chief { 16.0 } else { 14.0 };
    let (title_size, gap) = if is_chief { (17.0, 21.0) } else { (14.0, 18.0) };
    let top = center.y - (title_size + 14.0) / 2.0 - 2.0;
    frame.fill_text(canvas::Text {
        content: node.title.clone(),
        position: Point::new(left, top),
        color: TEXT.scale_alpha(fade),
        size: title_size.into(),
        font: bold(),
        ..canvas::Text::default()
    });
    let status_color: Color = match node.mood {
        Mood::NeedsUser => ORANGE,
        Mood::Busy => BLUE,
        Mood::Idle => MUTED,
    };
    frame.fill_text(canvas::Text {
        content: node.subtitle.clone(),
        position: Point::new(left, top + gap),
        color: status_color.scale_alpha(fade),
        size: 12.0.into(),
        ..canvas::Text::default()
    });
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
    pub phase: f32,
    pub color: Color,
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
        for step in 0..8 {
            let turn = step as f32 / 8.0;
            let angle = turn * std::f32::consts::TAU;
            let at = Point::new(
                center.x + angle.cos() * reach,
                center.y + angle.sin() * reach,
            );
            let age = (self.phase * 3.0 - turn).rem_euclid(1.0);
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

/// One spark on its way to a card's place on the board.
pub struct Spark {
    pub from: Point,
    /// Where the lead's line enters the board; the spark passes through it.
    pub plug: Option<Point>,
    /// The card's place: its top-left corner and its width.
    pub slot: Rectangle,
    /// How far the spark has flown (0 to 1).
    pub fly: f32,
    /// How far the card has opened (0 to 1).
    pub open: f32,
    pub color: Color,
}

/// A merged task celebrating in its place.
pub struct Cheer {
    /// The card's place.
    pub slot: Rectangle,
    /// How far the celebration has come (0 to 1).
    pub t: f32,
}

/// Lies on top of the map and the boards. Draws the sparks that fly into the
/// boards and open up into cards, like a unit appearing in a game, and the
/// celebration when a task is merged.
pub struct Sparks {
    pub sparks: Vec<Spark>,
    pub cheers: Vec<Cheer>,
    pub zoom: f32,
}

impl canvas::Program<Message> for Sparks {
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
        frame.scale(self.zoom);
        for spark in &self.sparks {
            draw_spark(&mut frame, spark);
        }
        for cheer in &self.cheers {
            draw_cheer(&mut frame, cheer);
        }
        vec![frame.into_geometry()]
    }
}

/// Task done: the card turns green, a check mark pops, a ring spreads and
/// confetti flies up and falls.
fn draw_cheer(frame: &mut Frame, cheer: &Cheer) {
    let t = cheer.t;
    if t <= 0.0 || t >= 1.0 {
        return;
    }
    let slot = cheer.slot;
    let left = 1.0 - t;
    let center = Point::new(slot.x + slot.width / 2.0, slot.y + slot.height / 2.0);
    let shape = Path::rounded_rectangle(
        Point::new(slot.x, slot.y),
        iced::Size::new(slot.width, slot.height),
        12.0.into(),
    );
    frame.fill(&shape, GREEN.scale_alpha(0.22 * left));
    frame.stroke(
        &shape,
        Stroke::default()
            .with_color(GREEN.scale_alpha(left))
            .with_width(1.0 + 2.0 * left),
    );
    // Two rings spread out.
    let out = 1.0 - left.powi(3);
    for (reach, alpha) in [(110.0, 0.8), (70.0, 0.45)] {
        frame.stroke(
            &Path::circle(center, 18.0 + reach * out),
            Stroke::default()
                .with_color(GREEN.scale_alpha(alpha * left * left))
                .with_width(2.5),
        );
    }
    // Confetti: up and out first, then gravity pulls it down.
    let colors = [GREEN, VIOLET, BLUE, ORANGE, Color::WHITE];
    for bit in 0..34 {
        let seed = bit as f32;
        let angle = -std::f32::consts::FRAC_PI_2 + ((seed * 0.618).fract() - 0.5) * 2.6;
        let speed = 150.0 + (seed * 37.0) % 170.0;
        let at = Point::new(
            center.x + angle.cos() * speed * t,
            center.y + angle.sin() * speed * t + 330.0 * t * t,
        );
        let color = colors[bit % colors.len()];
        let size = 2.2 + (bit % 3) as f32;
        let turn = seed + t * (6.0 + (bit % 4) as f32 * 3.0);
        // A small strip that tumbles: drawn as a short thick line.
        let tip = Point::new(
            at.x + turn.cos() * size * 1.6,
            at.y + turn.sin() * size * 1.6,
        );
        let tail = Point::new(
            at.x - turn.cos() * size * 1.6,
            at.y - turn.sin() * size * 1.6,
        );
        frame.stroke(
            &Path::line(tail, tip),
            Stroke::default()
                .with_color(color.scale_alpha(left.powf(0.6)))
                .with_width(size),
        );
    }
    // The check mark pops: a little too big first, then it settles.
    let pop = if t < 0.16 {
        t / 0.16 * 1.25
    } else if t < 0.3 {
        1.25 - (t - 0.16) / 0.14 * 0.25
    } else {
        1.0
    };
    let seen = ((1.0 - t) / 0.25).min(1.0);
    frame.fill(
        &Path::circle(center, 34.0 * pop),
        GREEN.scale_alpha(0.22 * seen),
    );
    frame.fill(&Path::circle(center, 24.0 * pop), GREEN.scale_alpha(seen));
    let mark = Path::new(|builder| {
        builder.move_to(Point::new(center.x - 10.0 * pop, center.y + 1.0 * pop));
        builder.line_to(Point::new(center.x - 3.0 * pop, center.y + 8.0 * pop));
        builder.line_to(Point::new(center.x + 11.0 * pop, center.y - 7.0 * pop));
    });
    frame.stroke(
        &mark,
        Stroke::default()
            .with_color(BG.scale_alpha(seen))
            .with_width(4.5 * pop)
            .with_line_cap(canvas::LineCap::Round)
            .with_line_join(canvas::LineJoin::Round),
    );
}

fn draw_spark(frame: &mut Frame, spark: &Spark) {
    let slot = spark.slot;
    let color = spark.color;
    let bright = mix(color, Color::WHITE, 0.55);
    let target = Point::new(slot.x + slot.width / 2.0, slot.y + 6.0);
    let place = |u: f32| -> Point {
        let u = u.clamp(0.0, 1.0);
        match spark.plug {
            Some(plug) if u < 0.35 => {
                let t = u / 0.35;
                Point::new(
                    spark.from.x + (plug.x - spark.from.x) * t,
                    spark.from.y + (plug.y - spark.from.y) * t,
                )
            }
            Some(plug) => bezier(
                plug,
                Point::new(plug.x, plug.y + 40.0),
                Point::new(target.x, target.y - 44.0),
                target,
                (u - 0.35) / 0.65,
            ),
            None => bezier(
                spark.from,
                Point::new(spark.from.x, spark.from.y - 54.0),
                Point::new(target.x, target.y - 70.0),
                target,
                u,
            ),
        }
    };
    if spark.fly > 0.0 && spark.open <= 0.0 {
        // Slow at the start, fast at the end, like something falling.
        let at = spark.fly * (0.35 + 0.65 * spark.fly);
        for tail in (1..14).rev() {
            let behind = at - tail as f32 * 0.022;
            if behind < 0.0 {
                continue;
            }
            let fade = 1.0 - tail as f32 / 14.0;
            frame.fill(
                &Path::circle(place(behind), 1.2 + 4.6 * fade),
                color.scale_alpha(fade * fade * 0.85),
            );
        }
        let head = place(at);
        frame.fill(&Path::circle(head, 20.0), color.scale_alpha(0.10));
        frame.fill(&Path::circle(head, 12.0), color.scale_alpha(0.22));
        frame.fill(&Path::circle(head, 5.5), bright);
        frame.fill(&Path::circle(head, 2.5), Color::WHITE);
    }
    if spark.open > 0.0 && spark.open < 1.0 {
        let open = spark.open;
        let left = 1.0 - open;
        // First the spark stretches sideways into a bar, then the bar
        // opens downward into the card.
        let wide = 1.0 - (1.0 - (open / 0.3).min(1.0)).powi(3);
        let half = (slot.width / 2.0 * wide).max(4.0);
        let depth = (open * slot.height).max(5.0);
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
        // The spark itself melts into the card.
        frame.fill(
            &Path::circle(target, 5.5 * (1.0 - wide) + 0.1),
            Color::WHITE.scale_alpha(1.0 - wide),
        );
        // Bits fly off where it hit.
        let out = 1.0 - left.powi(3);
        for bit in 0..14 {
            let angle = bit as f32 / 14.0 * std::f32::consts::TAU + 0.4;
            let reach = 8.0 + (40.0 + 26.0 * (bit % 3) as f32) * out;
            let at = Point::new(
                target.x + angle.cos() * reach * 1.6,
                target.y + 10.0 + angle.sin() * reach * 0.7,
            );
            frame.fill(
                &Path::circle(at, 2.6 * left + 0.4),
                bright.scale_alpha(left),
            );
        }
        // A ring that spreads out from the hit.
        frame.stroke(
            &Path::circle(target, 8.0 + 60.0 * out),
            Stroke::default()
                .with_color(color.scale_alpha(0.5 * left * left))
                .with_width(2.0),
        );
    }
}
