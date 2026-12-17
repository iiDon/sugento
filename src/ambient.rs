//! Slow motion that never ends: a spinner, a working card's breath, the
//! typing dots and the map's orbits (#358).
//!
//! It reads the clock while the screen is drawn, and the widget that shows
//! it asks for the next frame itself. So it redraws about ten times a second
//! without a message: the board is not rebuilt or laid out again for it,
//! only drawn. While the window is minimised it asks for no frames at all.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use iced::widget::canvas;

/// The time between two frames of slow motion: ten a second keep a pulse
/// or a spinner smooth.
pub const FRAME: Duration = Duration::from_millis(100);

static START: OnceLock<Instant> = OnceLock::new();

/// Seconds since the app started; drives smooth, never-ending motion.
pub fn clock() -> f32 {
    START.get_or_init(Instant::now).elapsed().as_secs_f32()
}

/// When slow motion wants its next frame after the frame drawn at `now`:
/// never while it is not shown (`live` is false, e.g. a minimised window).
pub fn next_frame(now: Instant, live: bool) -> Option<Instant> {
    live.then(|| now + FRAME)
}

/// What a moving canvas answers to an event: on each redraw, a request for
/// the next frame one `FRAME` later, while `live`.
pub fn on_event<M>(event: &iced::Event, live: bool) -> Option<canvas::Action<M>> {
    match event {
        iced::Event::Window(iced::window::Event::RedrawRequested(now)) => {
            next_frame(*now, live).map(canvas::Action::request_redraw_at)
        }
        _ => None,
    }
}

/// Asks for slow-motion frames and draws nothing. Sits next to motion that
/// is not a canvas of its own, such as the typing dots.
pub struct Ticker {
    pub live: bool,
}

impl<M> canvas::Program<M> for Ticker {
    type State = ();

    fn update(
        &self,
        _state: &mut (),
        event: &iced::Event,
        _bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<M>> {
        on_event(event, self.live)
    }

    fn draw(
        &self,
        _state: &(),
        _renderer: &iced::Renderer,
        _theme: &iced::Theme,
        _bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_motion_asks_for_ten_frames_a_second_and_none_when_hidden() {
        let now = Instant::now();
        assert_eq!(next_frame(now, true), Some(now + FRAME));
        assert_eq!(1000 / FRAME.as_millis(), 10);
        assert_eq!(next_frame(now, false), None);
    }

    #[test]
    fn a_redraw_asks_for_the_next_frame_and_other_events_do_not() {
        use iced::window::RedrawRequest;
        let now = Instant::now();
        let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(now));
        let asked = |event: &iced::Event, live| {
            on_event::<()>(event, live).map(|action| action.into_inner().1)
        };
        assert_eq!(asked(&redraw, true), Some(RedrawRequest::At(now + FRAME)));
        assert_eq!(asked(&redraw, false), None);
        let moved = iced::Event::Mouse(iced::mouse::Event::CursorLeft);
        assert_eq!(asked(&moved, true), None);
    }
}
