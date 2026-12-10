//! The map at the top: the orchestrator, a line down to each repo's lead,
//! and a dot that travels along a line when a message is sent.

use iced::widget::canvas::{self, Frame, Path, Stroke};
use iced::{Color, Point, Rectangle, Renderer, Theme, mouse};

use crate::Message;
use crate::model::AgentId;
use crate::style::{BLUE, CARD, GREEN, LINE, MUTED, ORANGE, TEXT, VIOLET, mix};

pub const HEIGHT: f32 = 210.0;
const CHIEF_Y: f32 = 56.0;
const LEAD_Y: f32 = 162.0;
const CHIEF_R: f32 = 30.0;
const LEAD_R: f32 = 22.0;

pub struct Node {
    pub id: AgentId,
    pub x: f32,
    pub title: String,
    pub subtitle: String,
    pub busy: bool,
    pub needs_user: bool,
    pub selected: bool,
}

pub struct MapView {
    pub chief: Option<Node>,
    pub leads: Vec<Node>,
    /// One per lead: where a travelling dot is (0 = at the chief, 1 = at the lead).
    pub pulses: Vec<Option<f32>>,
    /// Goes from 0 to 1 again and again; drives the spinning rings.
    pub phase: f32,
}

impl MapView {
    fn spots(&self) -> impl Iterator<Item = (&Node, Point, f32)> {
        let chief = self
            .chief
            .iter()
            .map(|node| (node, Point::new(node.x, CHIEF_Y), CHIEF_R));
        let leads = self
            .leads
            .iter()
            .map(|node| (node, Point::new(node.x, LEAD_Y), LEAD_R));
        chief.chain(leads)
    }

    fn hit(&self, at: Point) -> Option<AgentId> {
        self.spots()
            .find(|(_, center, radius)| center.distance(at) <= radius + 6.0)
            .map(|(node, _, _)| node.id)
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
            for (index, lead) in self.leads.iter().enumerate() {
                let to = Point::new(lead.x, LEAD_Y - LEAD_R);
                let middle = (from.y + to.y) / 2.0;
                let (c1, c2) = (Point::new(from.x, middle), Point::new(to.x, middle));
                let line = Path::new(|builder| {
                    builder.move_to(from);
                    builder.bezier_curve_to(c1, c2, to);
                });
                let live = chief.busy || lead.busy;
                let color = if live { mix(LINE, BLUE, 0.55) } else { LINE };
                frame.stroke(&line, Stroke::default().with_color(color).with_width(2.0));
                if let Some(Some(t)) = self.pulses.get(index) {
                    let dot = bezier(from, c1, c2, to, *t);
                    frame.fill(&Path::circle(dot, 9.0), BLUE.scale_alpha(0.25));
                    frame.fill(&Path::circle(dot, 4.5), BLUE);
                }
            }
        }
        for (node, center, radius) in self.spots() {
            draw_node(&mut frame, node, center, radius, self.phase);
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

fn draw_node(frame: &mut Frame, node: &Node, center: Point, radius: f32, phase: f32) {
    let accent = if node.needs_user {
        ORANGE
    } else if node.busy {
        BLUE
    } else {
        GREEN
    };
    if node.selected {
        frame.fill(
            &Path::circle(center, radius + 9.0),
            VIOLET.scale_alpha(0.18),
        );
    }
    frame.fill(&Path::circle(center, radius), mix(CARD, accent, 0.16));
    let ring = if node.selected {
        VIOLET
    } else {
        mix(LINE, accent, 0.6)
    };
    frame.stroke(
        &Path::circle(center, radius),
        Stroke::default().with_color(ring).with_width(2.0),
    );
    if node.busy {
        // A short arc that goes round while the agent is working.
        let start = phase * std::f32::consts::TAU;
        let arc = Path::new(|builder| {
            builder.arc(canvas::path::Arc {
                center,
                radius: radius + 5.0,
                start_angle: iced::Radians(start),
                end_angle: iced::Radians(start + 1.7),
            });
        });
        frame.stroke(&arc, Stroke::default().with_color(BLUE).with_width(3.0));
    }
    frame.fill(&Path::circle(center, radius * 0.28), accent);

    let left = center.x + radius + 14.0;
    label(
        frame,
        &node.title,
        Point::new(left, center.y - 17.0),
        15.0,
        TEXT,
    );
    let status = if node.needs_user {
        "needs you"
    } else if node.busy {
        "working"
    } else {
        "idle"
    };
    let line = format!("{}  ·  {status}", node.subtitle);
    label(frame, &line, Point::new(left, center.y + 3.0), 12.0, MUTED);
}

fn label(frame: &mut Frame, content: &str, position: Point, size: f32, color: Color) {
    frame.fill_text(canvas::Text {
        content: content.to_owned(),
        position,
        color,
        size: size.into(),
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
