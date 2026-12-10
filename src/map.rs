//! The map at the top: the orchestrator, a line down to each repo's lead,
//! and dots that travel along a line when work goes down or a report comes up.

use iced::widget::canvas::{self, Frame, Path, Stroke};
use iced::{Color, Point, Rectangle, Renderer, Theme, mouse};

use crate::Message;
use crate::model::AgentId;
use crate::style::{BG, BLUE, GREEN, LINE, MUTED, ORANGE, TEXT, VIOLET, bold, mix};

pub const HEIGHT: f32 = 196.0;
const CHIEF_Y: f32 = 48.0;
const LEAD_Y: f32 = 156.0;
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
}

/// What moves on one lead's line.
pub struct Flow {
    /// A single message on its way: position from the orchestrator (0) to
    /// the lead (1), and whether it travels down.
    pub pulse: Option<(f32, bool)>,
    /// The lead is working: a steady stream of small dots goes down.
    pub stream: bool,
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
        if let Some(chief) = &self.chief {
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
                if flow.stream {
                    for step in 0..3 {
                        let t = (self.phase + step as f32 / 3.0) % 1.0;
                        let dot = bezier(from, c1, c2, to, t);
                        frame.fill(&Path::circle(dot, 3.0), BLUE.scale_alpha(0.55 * fade));
                    }
                }
                if let Some((t, down)) = flow.pulse {
                    let color = if down { BLUE } else { GREEN };
                    let dot = bezier(from, c1, c2, to, t);
                    frame.fill(&Path::circle(dot, 10.0), color.scale_alpha(0.22));
                    frame.fill(&Path::circle(dot, 5.0), color);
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

fn bezier(p0: Point, p1: Point, p2: Point, p3: Point, t: f32) -> Point {
    let u = 1.0 - t;
    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    Point::new(
        a * p0.x + b * p1.x + c * p2.x + d * p3.x,
        a * p0.y + b * p1.y + c * p2.y + d * p3.y,
    )
}
