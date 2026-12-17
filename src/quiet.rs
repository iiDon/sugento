//! Keeps a scroll view from reporting a scroll that did not happen (#366).
//!
//! iced's scrollable reports its viewport after every redraw in which its
//! content changed size, even when the offset stayed the same. A card that
//! flies out of a lane, or opens in one, changes the lane's height on every
//! frame. Each report is a message, each message rebuilds the whole board,
//! and the rebuilt board is drawn at a new time with a new height, which
//! sends the next report: a steady storm of rebuilds while a card moves.
//! This wrapper drops the reports the app already knows.

use iced::advanced::widget::{Operation, Tree, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, overlay, renderer};
use iced::{Element, Event, Length, Rectangle, Renderer, Size, Theme, Vector, mouse, window};

use crate::Message;

/// `content` with every message that `fresh` says is old news dropped.
pub fn only<'a>(
    content: impl Into<Element<'a, Message>>,
    fresh: impl Fn(&Message) -> bool + 'a,
) -> Element<'a, Message> {
    Element::new(Quiet {
        content: content.into(),
        fresh: Box::new(fresh),
    })
}

/// Is this scroll offset news, next to the one the app keeps?
pub fn moved(known: f32, now: f32) -> bool {
    (known - now).abs() > 0.01
}

/// Passes everything through to `content` unchanged; only the messages
/// it publishes are filtered. Its tree is the content's own, so wrapping a
/// scroll view keeps its offset.
struct Quiet<'a> {
    content: Element<'a, Message>,
    fresh: Box<dyn Fn(&Message) -> bool + 'a>,
}

impl Widget<Message, Theme, Renderer> for Quiet<'_> {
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
        let mut published = Vec::new();
        let mut inner = Shell::new(&mut published);
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, &mut inner, viewport,
        );
        // Everything but the messages goes on as it came.
        if inner.is_event_captured() {
            shell.capture_event();
        }
        match inner.redraw_request() {
            window::RedrawRequest::NextFrame => shell.request_redraw(),
            window::RedrawRequest::At(at) => shell.request_redraw_at(at),
            window::RedrawRequest::Wait => {}
        }
        if inner.is_layout_invalid() {
            shell.invalidate_layout();
        }
        if inner.are_widgets_invalid() {
            shell.invalidate_widgets();
        }
        shell.input_method_mut().merge(inner.input_method());
        drop(inner);
        for message in published {
            if (self.fresh)(&message) {
                shell.publish(message);
            }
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

#[cfg(test)]
mod tests {
    use iced::widget::{container, scrollable, text};
    use iced_test::Simulator;

    use super::*;

    /// A lane of cards taller than its window. `known` is where the app
    /// thinks it is scrolled to.
    fn lane<'a>(known: Option<f32>) -> Element<'a, Message> {
        let cards = scrollable(container(text("card")).height(400.0))
            .width(200.0)
            .height(100.0)
            .on_scroll(|view| Message::LaneScrolled(0, 1, view.absolute_offset().y));
        only(cards, move |message| match message {
            Message::LaneScrolled(.., at) => known.is_none_or(|known| moved(known, *at)),
            _ => true,
        })
    }

    fn redraw() -> Event {
        Event::Window(window::Event::RedrawRequested(iced::time::Instant::now()))
    }

    fn scrolled(known: Option<f32>, events: Vec<Event>) -> Vec<Message> {
        let mut screen = Simulator::with_size(
            iced::Settings::default(),
            Size::new(200.0, 100.0),
            lane(known),
        );
        screen.point_at(iced::Point::new(50.0, 50.0));
        let _ = screen.simulate(events);
        screen.into_messages().collect()
    }

    #[test]
    fn only_a_real_scroll_is_news() {
        assert!(!moved(120.0, 120.0));
        assert!(!moved(120.0, 120.004));
        assert!(moved(120.0, 121.0));
        assert!(moved(0.0, 0.5));
    }

    #[test]
    fn a_redraw_that_did_not_scroll_sends_nothing() {
        // Without the filter a plain redraw reports the lane (the storm).
        assert_eq!(scrolled(None, vec![redraw()]).len(), 1);
        assert!(scrolled(Some(0.0), vec![redraw()]).is_empty());
        // A real scroll still gets through.
        let wheel = Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x: 0.0, y: -1.0 },
        });
        let sent = scrolled(Some(0.0), vec![wheel]);
        assert!(
            matches!(sent[..], [Message::LaneScrolled(0, 1, at)] if at > 0.0),
            "{sent:?}"
        );
    }
}
