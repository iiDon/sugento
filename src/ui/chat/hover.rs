//! The action bar of a message (Quote, Copy, ...). It shows while the pointer
//! is over the message, or while the keyboard is on one of its buttons, and
//! is hidden otherwise, so the chat reads as words and not as buttons.
//!
//! The bar is always laid out and always walked by Tab: only its drawing is
//! held back. Nothing is measured again when it shows, so a long chat stays
//! smooth.

use iced::advanced::layout::{Layout, Limits, Node};
use iced::advanced::widget::{Operation, Tree, tree};
use iced::advanced::{Clipboard, Shell, mouse, overlay, renderer};
use iced::{Element, Event, Length, Rectangle, Renderer, Size, Theme, Vector, window};

use crate::Message;
use crate::style::sp;

/// Where the bar goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Over the top right corner of the message: an agent's reply or card.
    Over,
    /// Outside, left of the message: the user's bubble, which sits right.
    Before { stacked: bool },
    /// A continuation has no header to draw over. Keep its text selectable.
    Beside,
    /// Outside, right of the message: a short note in the middle.
    After,
}

/// A message with its bar.
pub fn actions<'a>(
    content: impl Into<Element<'a, Message>>,
    bar: impl Into<Element<'a, Message>>,
    side: Side,
) -> Element<'a, Message> {
    Element::new(Reveal {
        content: content.into(),
        bar: bar.into(),
        side,
        pinned: false,
    })
}

/// A message with its bar always shown, as if hovered: for screenshots.
pub fn pinned<'a>(
    content: impl Into<Element<'a, Message>>,
    bar: impl Into<Element<'a, Message>>,
    side: Side,
) -> Element<'a, Message> {
    Element::new(Reveal {
        content: content.into(),
        bar: bar.into(),
        side,
        pinned: true,
    })
}

struct Reveal<'a> {
    content: Element<'a, Message>,
    bar: Element<'a, Message>,
    side: Side,
    pinned: bool,
}

#[derive(Default)]
struct State {
    /// Whether the bar was shown when last drawn.
    drawn: bool,
}

impl Reveal<'_> {
    fn shown(&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor) -> bool {
        let mut parts = layout.children();
        let (Some(content), Some(bar)) = (parts.next(), parts.next()) else {
            return false;
        };
        // Bridge the small gap between a bubble and its controls, without
        // revealing a bar on empty space beside the rest of a tall message.
        let content = content.bounds();
        let bar = bar.bounds();
        let hovered = cursor.is_over(content)
            || cursor.is_over(bar)
            || cursor.is_over(Rectangle {
                height: bar.height.min(content.height),
                ..content.union(&bar)
            });
        self.pinned || hovered || crate::focus::has_focus(&tree.children[1])
    }
}

impl iced::advanced::Widget<Message, Theme, Renderer> for Reveal<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content), Tree::new(&self.bar)]
    }
    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&[self.content.as_widget(), self.bar.as_widget()]);
    }
    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }
    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &Limits) -> Node {
        // No header on a continuation or note: leave a gutter for the
        // actions so they cannot intercept selection (including RTL text).
        let gutter = matches!(
            self.side,
            Side::Before { stacked: true } | Side::Beside | Side::After
        );
        let mut loose = limits.loose();
        if gutter {
            loose = loose.max_width(limits.max().width / 2.0);
        }
        let bar = self
            .bar
            .as_widget_mut()
            .layout(&mut tree.children[1], renderer, &loose);
        let space = bar.size().width + sp::S6;
        let available = if gutter {
            limits.shrink(Size::new(space, 0.0))
        } else {
            *limits
        };
        let content =
            self.content
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, &available);
        let mut outer = content.size();
        let (x, bar_x) = match self.side {
            Side::Over => (0.0, (outer.width - bar.size().width).max(0.0)),
            Side::Before { .. } => {
                // Wide bubbles have no room on the left. The bar can share
                // their header, but must stay inside the scroll viewport.
                let left = space.min((limits.max().width - outer.width).max(0.0));
                outer.width += left;
                (left, 0.0)
            }
            Side::Beside | Side::After => {
                let left = if self.side == Side::After {
                    space.min((limits.max().width - outer.width - space).max(0.0))
                } else {
                    0.0
                };
                outer.width += left + space;
                (left, outer.width - bar.size().width)
            }
        };
        outer.height = outer.height.max(bar.size().height);
        Node::with_children(
            outer,
            vec![content.move_to((x, 0.0)), bar.move_to((bar_x, 0.0))],
        )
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
        use iced::advanced::Renderer as _;
        let shown = self.shown(tree, layout, cursor);
        let mut parts = layout.children();
        let (Some(content), Some(bar)) = (parts.next(), parts.next()) else {
            return;
        };
        // The pointer on the bar is not on the words under it.
        let under = if shown && cursor.is_over(bar.bounds()) {
            mouse::Cursor::Unavailable
        } else {
            cursor
        };
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            content,
            under,
            viewport,
        );
        if shown {
            // A layer of its own, so the words under it do not show through.
            renderer.with_layer(*viewport, |renderer| {
                self.bar.as_widget().draw(
                    &tree.children[1],
                    renderer,
                    theme,
                    style,
                    bar,
                    cursor,
                    viewport,
                );
            });
        }
    }
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        // Tab reaches the bar after the words, also while it is hidden.
        operation.container(None, layout.bounds());
        operation.traverse(&mut |operation| {
            for ((child, state), part) in [&mut self.content, &mut self.bar]
                .into_iter()
                .zip(&mut tree.children)
                .zip(layout.children())
            {
                child
                    .as_widget_mut()
                    .operate(state, part, renderer, operation);
            }
        });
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
        let shown = self.shown(tree, layout, cursor);
        let mut parts = layout.children();
        let (Some(content), Some(bar)) = (parts.next(), parts.next()) else {
            return;
        };
        // The bar is on top: it takes a click before the words under it.
        self.bar.as_widget_mut().update(
            &mut tree.children[1],
            event,
            bar,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if !shell.is_event_captured() {
            let under = if shown && cursor.is_over(bar.bounds()) {
                mouse::Cursor::Unavailable
            } else {
                cursor
            };
            self.content.as_widget_mut().update(
                &mut tree.children[0],
                event,
                content,
                under,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
        // Drawn again only when the bar comes or goes, as iced's button does.
        let state = tree.state.downcast_mut::<State>();
        if let Event::Window(window::Event::RedrawRequested(_)) = event {
            state.drawn = shown;
        } else if state.drawn != shown {
            shell.request_redraw();
        }
    }
    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        let mut parts = layout.children();
        let (Some(content), Some(bar)) = (parts.next(), parts.next()) else {
            return mouse::Interaction::None;
        };
        if cursor.is_over(bar.bounds()) {
            return self.bar.as_widget().mouse_interaction(
                &tree.children[1],
                bar,
                cursor,
                viewport,
                renderer,
            );
        }
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            content,
            cursor,
            viewport,
            renderer,
        )
    }
    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        let mut parts = layout.children();
        let (content, bar) = (parts.next()?, parts.next()?);
        // The time's tooltip in the words, and a tooltip in the bar (why
        // Retry is off).
        let (words, rest) = tree.children.split_at_mut(1);
        let overlays: Vec<_> = [
            self.content.as_widget_mut().overlay(
                &mut words[0],
                content,
                renderer,
                viewport,
                translation,
            ),
            self.bar
                .as_widget_mut()
                .overlay(&mut rest[0], bar, renderer, viewport, translation),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!overlays.is_empty()).then(|| overlay::Group::with_children(overlays).overlay())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::Point;
    use iced::advanced::renderer::Headless;
    use iced::advanced::widget::operation::{Focusable, Outcome, focusable};
    use iced::advanced::widget::{Id, Operation};
    use iced::widget::{column, text};
    use iced_runtime::UserInterface;

    const SIZE: Size = Size::new(400.0, 120.0);

    /// Where the buttons are, in Tab order.
    fn stops(ui: &mut UserInterface<'_, Message, Theme, Renderer>, r: &Renderer) -> Vec<Rectangle> {
        struct Probe(Vec<Rectangle>);
        impl Operation for Probe {
            fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
                operate(self);
            }
            fn focusable(&mut self, _: Option<&Id>, bounds: Rectangle, _: &mut dyn Focusable) {
                self.0.push(bounds);
            }
        }
        let mut probe = Probe(Vec::new());
        ui.operate(r, &mut probe);
        probe.0
    }

    /// Whether anything but the background is drawn inside `area`.
    fn drawn(
        ui: &mut UserInterface<'_, Message, Theme, Renderer>,
        r: &mut Renderer,
        cursor: mouse::Cursor,
        area: Rectangle,
    ) -> bool {
        use iced::theme::Base;
        let theme = crate::style::theme();
        let base = theme.base();
        let style = renderer::Style {
            text_color: base.text_color,
        };
        ui.draw(r, &theme, &style, cursor);
        let (w, h) = (SIZE.width as u32, SIZE.height as u32);
        let rgba = r.screenshot(Size::new(w, h), 1.0, base.background_color);
        let background = &rgba[0..4];
        // Inside the button, clear of the focus ring around it.
        let area = area.shrink(1.0);
        let (x0, y0) = (area.x.ceil() as u32, area.y.ceil() as u32);
        let (x1, y1) = ((area.x + area.width) as u32, (area.y + area.height) as u32);
        (y0..y1).any(|y| {
            (x0..x1).any(|x| {
                let at = ((y * w + x) * 4) as usize;
                &rgba[at..at + 4] != background
            })
        })
    }

    #[test]
    fn actions_fit_a_narrow_chat_even_beside_a_full_width_message() {
        let mut r = iced::futures::executor::block_on(<Renderer as Headless>::new(
            iced::Font::DEFAULT,
            iced::Pixels(crate::style::text_size::TITLE),
            Some("tiny-skia"),
        ))
        .expect("headless renderer");
        let width = crate::layout::CHAT_MIN - 2.0 * crate::ui::PAD;
        for side in [
            Side::Before { stacked: false },
            Side::Before { stacked: true },
            Side::After,
            Side::Beside,
        ] {
            let extra = crate::focus::button(text(crate::words::MOVE_TO_CARD))
                .on_press(Message::MovePick(Some(1)));
            let bar =
                super::super::message::actions_bar("مرحبا", Some("مرحبا"), Some(extra.into()));
            let body = text("مرحبا بالعالم").width(Length::Fill);
            let view = actions(body, bar, side);
            let size = Size::new(width, SIZE.height);
            let mut ui = UserInterface::build(view, size, Default::default(), &mut r);
            let buttons = stops(&mut ui, &r);
            assert_eq!(buttons.len(), 3, "{side:?}: {buttons:?}");
            for bounds in buttons {
                assert!(
                    bounds.x >= 0.0 && bounds.x + bounds.width <= width,
                    "{side:?}: {bounds:?}"
                );
            }
        }
    }

    #[test]
    fn the_bar_shows_on_hover_and_on_tab_and_enter_presses_it() {
        let mut r = iced::futures::executor::block_on(<Renderer as Headless>::new(
            iced::Font::DEFAULT,
            iced::Pixels(crate::style::text_size::TITLE),
            Some("tiny-skia"),
        ))
        .expect("headless renderer");
        let quote = Message::QuoteWords("Hello there".to_owned());
        let bar = crate::focus::button(text("Quote")).on_press(quote);
        let view = column![actions(text("Hello there"), bar, Side::After)].padding(sp::S20);
        let mut ui = UserInterface::build(view, SIZE, Default::default(), &mut r);
        // Hidden, yet a Tab stop: the keyboard reaches it.
        let stops = stops(&mut ui, &r);
        assert_eq!(stops.len(), 1, "the bar's button is a Tab stop");
        let button = stops[0];
        let idle = mouse::Cursor::Unavailable;
        assert!(!drawn(&mut ui, &mut r, idle, button), "hidden at rest");
        // The pointer on the words shows it.
        let on_words = mouse::Cursor::Available(Point::new(button.x - sp::S20, button.center_y()));
        assert!(drawn(&mut ui, &mut r, on_words, button), "shown on hover");
        let between = mouse::Cursor::Available(Point::new(button.x - sp::S2, button.center_y()));
        assert!(drawn(&mut ui, &mut r, between, button), "crossing the gap");
        let away = mouse::Cursor::Available(Point::new(390.0, 110.0));
        assert!(!drawn(&mut ui, &mut r, away, button), "hidden again");
        // Tab shows it, and Enter presses it.
        let mut op: Box<dyn Operation<()>> = Box::new(focusable::focus_next());
        loop {
            ui.operate(&r, op.as_mut());
            match op.finish() {
                Outcome::Chain(next) => op = next,
                _ => break,
            }
        }
        assert!(drawn(&mut ui, &mut r, idle, button), "shown while focused");
        let enter = iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter);
        let events: Vec<Event> = iced_test::simulator::tap_key(enter, None).collect();
        let mut messages = Vec::new();
        ui.update(
            &events,
            idle,
            &mut r,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        assert!(matches!(messages.as_slice(), [Message::QuoteWords(w)] if w == "Hello there"));
        assert_eq!(
            self::stops(&mut ui, &r),
            stops,
            "hover never moves a button"
        );
    }
}
