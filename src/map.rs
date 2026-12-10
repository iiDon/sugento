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
const LEAD_Y: f32 = 150.0;
const CHIEF_R: f32 = 28.0;
const LEAD_R: f32 = 18.0;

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
}

/// What moves on one lead's line.
pub struct Flow {
    /// A single message on its way: position from the orchestrator (0) to
    /// the lead (1), and whether it travels down.
    pub pulse: Option<(f32, bool)>,
    /// The lead is working: a steady stream of small dots goes down.
    pub stream: bool,
    /// Workers being started right now, each from 0 (asked for) to 1 (on
    /// the board).
    pub births: Vec<f32>,
}

pub struct MapView {
    pub chief: Option<Node>,
    pub leads: Vec<Node>,
    pub flows: Vec<Flow>,
    /// Goes from 0 to 1 again and again; drives everything that moves.
    pub phase: f32,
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
            let id = self.hit(cursor.position_in(bounds)?)?;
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
        let wave = (self.phase * std::f32::consts::TAU).sin() * 0.5 + 0.5;
        if let Some(chief) = &self.chief {
            let center = Point::new(chief.x, CHIEF_Y);
            // The orchestrator breathes, so the map never looks frozen.
            frame.fill(
                &Path::circle(center, CHIEF_R + 7.0 + 5.0 * wave),
                VIOLET.scale_alpha(0.05 + 0.05 * wave),
            );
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
                let down_to = Point::new(lead.drop_x, bounds.height);
                let d1 = Point::new(down_from.x, down_from.y + 22.0);
                let d2 = Point::new(down_to.x, down_to.y - 24.0);
                if !lead.dim {
                    let drop = Path::new(|builder| {
                        builder.move_to(down_from);
                        builder.bezier_curve_to(d1, d2, down_to);
                    });
                    frame.stroke(
                        &drop,
                        Stroke::default()
                            .with_color(LINE.scale_alpha(0.7))
                            .with_width(1.5),
                    );
                }
                if flow.stream {
                    for step in 0..3 {
                        let t = (self.phase + step as f32 / 3.0) % 1.0;
                        let dot = bezier(from, c1, c2, to, t);
                        frame.fill(&Path::circle(dot, 3.0), BLUE.scale_alpha(0.55 * fade));
                    }
                } else {
                    // A faint dot drifts down even when nothing happens.
                    let dot = bezier(from, c1, c2, to, self.phase);
                    frame.fill(&Path::circle(dot, 2.0), MUTED.scale_alpha(0.28 * fade));
                }
                if let Some((t, down)) = flow.pulse {
                    let color = if down { BLUE } else { GREEN };
                    for tail in (0..6).rev() {
                        let back = tail as f32 * 0.03;
                        let at = if down { t - back } else { t + back };
                        if !(0.0..=1.0).contains(&at) {
                            continue;
                        }
                        let dot = bezier(from, c1, c2, to, at);
                        let size = 5.0 - tail as f32 * 0.6;
                        let alpha = 1.0 - tail as f32 / 6.0;
                        frame.fill(&Path::circle(dot, size), color.scale_alpha(alpha * alpha));
                    }
                    let dot = bezier(from, c1, c2, to, t);
                    frame.fill(&Path::circle(dot, 11.0), color.scale_alpha(0.2));
                }
                for &birth in &flow.births {
                    let lead_center = Point::new(lead.x, LEAD_Y);
                    draw_birth(
                        &mut frame,
                        birth,
                        center,
                        lead_center,
                        [from, c1, c2, to],
                        [down_from, d1, d2, down_to],
                    );
                }
            }
        }
        for (node, center, radius, is_chief) in self.spots() {
            draw_node(&mut frame, node, center, radius, is_chief, self.phase);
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

fn draw_node(
    frame: &mut Frame,
    node: &Node,
    center: Point,
    radius: f32,
    is_chief: bool,
    phase: f32,
) {
    let fade = if node.dim { 0.45 } else { 1.0 };
    let accent = match (node.mood, is_chief) {
        (Mood::NeedsUser, _) => ORANGE,
        (Mood::Busy, _) => BLUE,
        (Mood::Idle, true) => VIOLET,
        (Mood::Idle, false) => GREEN,
    };
    if node.selected {
        frame.fill(
            &Path::circle(center, radius + 8.0),
            accent.scale_alpha(0.14),
        );
    }
    // A solid disc first, so the lines never show through the node.
    frame.fill(&Path::circle(center, radius), BG);
    frame.fill(
        &Path::circle(center, radius),
        mix(BG, accent, 0.16).scale_alpha(fade),
    );
    frame.stroke(
        &Path::circle(center, radius),
        Stroke::default()
            .with_color(accent.scale_alpha(fade))
            .with_width(2.5),
    );
    if is_chief {
        frame.fill(&Path::circle(center, 8.0), accent.scale_alpha(fade));
    }
    if node.mood == Mood::Busy {
        // A short arc that goes round while the agent is working.
        let start = phase * std::f32::consts::TAU * 2.0;
        let arc = Path::new(|builder| {
            builder.arc(canvas::path::Arc {
                center,
                radius: radius + 6.0,
                start_angle: iced::Radians(start),
                end_angle: iced::Radians(start + 1.4),
            });
        });
        frame.stroke(
            &arc,
            Stroke::default()
                .with_color(BLUE)
                .with_width(2.5)
                .with_line_cap(canvas::LineCap::Round),
        );
    }

    let left = center.x + radius + 14.0;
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
/// and the spark falls onto the board, where it lands with a splash.
fn draw_birth(
    frame: &mut Frame,
    p: f32,
    chief: Point,
    lead: Point,
    down: [Point; 4],
    drop: [Point; 4],
) {
    let part = |from: f32, to: f32| ((p - from) / (to - from)).clamp(0.0, 1.0);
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
    let send = part(0.0, 0.25);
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
    let run = part(0.02, 0.42);
    if run > 0.0 && run < 1.0 {
        comet(frame, down, run * run * (3.0 - 2.0 * run));
    }
    // 3. The lead bursts.
    let burst = part(0.38, 0.66);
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
    // 4. The new worker falls onto the board, faster and faster.
    let fall = part(0.46, 0.78);
    if fall > 0.0 && fall < 1.0 {
        comet(frame, drop, fall * fall);
    }
    // 5. It lands.
    let land = part(0.76, 1.0);
    if land > 0.0 && land < 1.0 {
        let spot = drop[3];
        frame.fill(
            &Path::circle(spot, 10.0 + 34.0 * land),
            VIOLET.scale_alpha(0.3 * (1.0 - land)),
        );
        ring(frame, spot, 6.0 + 44.0 * land, 0.9 * (1.0 - land), 2.0);
        frame.fill(&Path::circle(spot, 5.0 * (1.0 - land)), glow);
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
