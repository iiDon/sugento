//! Slow motion that never ends: a spinner, a working card's breath, the
//! typing dots and the map's orbits (#358).
//!
//! It reads the clock while the screen is drawn, and the widget that shows
//! it asks for the next frame itself. So it redraws about ten times a second
//! without a message: the board is not rebuilt or laid out again for it,
//! only drawn. While the window is minimised it asks for no frames at all.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, renderer, widget::Tree};
use iced::{Element, Event, Fill, Length, Rectangle, Renderer, Size, Theme, mouse, window};

use crate::Message;

/// The time between two frames of slow motion: ten a second keep a pulse
/// or a spinner smooth.
pub const FRAME: Duration = Duration::from_millis(100);
/// The time between two frames of fast motion (a slide, a glow, a flying
/// spark): about 60 a second.
pub const GLIDE: Duration = Duration::from_nanos(16_666_667);

static START: OnceLock<Instant> = OnceLock::new();

/// Seconds since the app started; drives smooth, never-ending motion.
pub fn clock() -> f32 {
    START.get_or_init(Instant::now).elapsed().as_secs_f32()
}

/// The overlay fits its content. A zero-sized child is discarded by
/// iced's Stack, so it would never receive a redraw when animating alone.
pub fn animate<'a>(content: impl Into<Element<'a, Message>>, live: bool) -> Element<'a, Message> {
    let content = content.into();
    if live {
        iced::widget::stack![
            content,
            Element::new(Ticker {
                every: FRAME,
                until: None
            })
        ]
        .into()
    } else {
        content
    }
}

/// Like `animate`, for fast motion that ends by itself: about 60 frames a
/// second until `until`, then none. `None`: nothing moves.
pub fn glide<'a>(
    content: impl Into<Element<'a, Message>>,
    until: Option<Instant>,
) -> Element<'a, Message> {
    // Keep the strip's scrollable in the same tree when a glow starts
    // or ends, so the user stays on the same row of chips.
    let content = content.into();
    let mut layers = iced::widget::stack![content];
    if let Some(until) = until {
        layers = layers.push(Element::new(Ticker {
            every: GLIDE,
            until: Some(until),
        }));
    }
    layers.into()
}

/// A canvas receives events even when scrolled out of view. Only a widget's
/// update gets the viewport, so schedule frames here for all slow motion.
struct Ticker {
    /// The time between two frames.
    every: Duration,
    /// No frames are asked for from this moment on.
    until: Option<Instant>,
}

impl Widget<Message, Theme, Renderer> for Ticker {
    fn size(&self) -> Size<Length> {
        Size::new(Fill, Fill)
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.max())
    }

    fn update(
        &mut self,
        _: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if let Event::Window(window::Event::RedrawRequested(now)) = event
            && layout.bounds().intersects(viewport)
            && self.until.is_none_or(|until| *now < until)
        {
            shell.request_redraw_at(*now + self.every);
        }
    }

    fn draw(
        &self,
        _: &Tree,
        _: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
    }
}
