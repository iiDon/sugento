//! Slow motion that never ends: a spinner, a working card's breath, the
//! typing dots and the map's orbits (#358).
//!
//! It reads the clock while the screen is drawn, and the widget that shows
//! it asks for the next frame itself. So it redraws about ten times a second
//! without a message: the board is not rebuilt or laid out again for it,
//! only drawn. While the window is minimised it asks for no frames at all.
//!
//! Each frame draws the whole window, so motion the user cannot see must
//! not ask for one (#526): not while scrolled out of view, not under a
//! popup (`hush`), and not with Reduce motion on (the caller passes
//! `live: false`, so no ticker is made).

use std::cell::Cell;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use iced::advanced::widget::{Operation, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, overlay, renderer, widget::Tree};
use iced::{Element, Event, Fill, Length, Rectangle, Renderer, Size, Theme, Vector, mouse, window};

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

thread_local! {
    /// How many `hush`ed layers the event being handled is inside. Events
    /// are handled on the UI thread, one widget after the other.
    static HUSHED: Cell<u32> = const { Cell::new(0) };
}

/// Motion inside `content` asks for no frames while `hushed` (a popup
/// covers it) or while `content` is out of view.
///
/// A scroll view hands its children its own window as the viewport, not
/// the part of it that shows. So a card in a lane that is scrolled
/// sideways out of the board would still think it is seen. Wrap each
/// scroll view that sits inside another one.
pub fn hush<'a>(content: impl Into<Element<'a, Message>>, hushed: bool) -> Element<'a, Message> {
    Element::new(Hush {
        content: content.into(),
        hushed,
    })
}

/// Passes everything through to `content` unchanged; its tree is the
/// content's own, so wrapping a scroll view keeps its offset.
struct Hush<'a> {
    content: Element<'a, Message>,
    hushed: bool,
}

impl Widget<Message, Theme, Renderer> for Hush<'_> {
    fn tag(&self) -> tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.content.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content.as_widget_mut().layout(tree, renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        // Only frames are held back: every other event goes on as it came,
        // so buttons and text fields under a popup keep their state.
        let quiet = matches!(event, Event::Window(window::Event::RedrawRequested(_)))
            && (self.hushed || !seen(layout.bounds(), viewport));
        if quiet {
            HUSHED.with(|h| h.set(h.get() + 1));
        }
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
        );
        if quiet {
            HUSHED.with(|h| h.set(h.get() - 1));
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content
            .as_widget()
            .draw(tree, renderer, theme, style, layout, cursor, viewport);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}

/// Does any of `bounds` show in `viewport`? Something folded to nothing
/// (a closing pane, a folding column) shows nothing.
fn seen(bounds: Rectangle, viewport: &Rectangle) -> bool {
    bounds.width >= 1.0
        && bounds.height >= 1.0
        && bounds
            .intersection(viewport)
            .is_some_and(|shown| shown.width >= 1.0 && shown.height >= 1.0)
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
            && HUSHED.with(Cell::get) == 0
            && seen(layout.bounds(), viewport)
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
