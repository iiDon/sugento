//! Keyboard focus for buttons. iced's own button never takes focus, so Tab
//! skipped every button and nothing showed where the keyboard was. `button`
//! here is a drop-in: same calls as iced's, but Tab reaches it, a violet ring
//! shows it is focused, and Enter or Space presses it (like a click, so any
//! confirmation the button opens still opens).

use iced::advanced::layout::{Layout, Limits, Node};
use iced::advanced::widget::{Operation, Tree, operation, tree};
use iced::advanced::{Clipboard, Shell, mouse, overlay, renderer};
use iced::widget::button::{Status, Style};
use iced::{Border, Element, Event, Length, Padding, Rectangle, Renderer, Size, Theme, Vector};
use iced::{keyboard, widget};

use crate::Message;
use crate::style::{VIOLET, radius, sp};

pub const COMPOSER: &str = "chat-composer";

/// A button can take focus, and adding or removing a chip or held message
/// can move the editor to a new position in iced's widget tree.
pub fn composer() -> iced::Task<Message> {
    widget::operation::focus(COMPOSER)
}

/// A button the keyboard can reach. Builds like `iced::widget::button`.
pub struct Button<'a> {
    inner: widget::Button<'a, Message>,
    press: Option<Message>,
    id: Option<String>,
}

pub fn button<'a>(content: impl Into<Element<'a, Message>>) -> Button<'a> {
    Button {
        inner: widget::button(content),
        press: None,
        id: None,
    }
}

impl<'a> Button<'a> {
    pub fn on_press(mut self, message: Message) -> Self {
        self.press = Some(message.clone());
        self.inner = self.inner.on_press(message);
        self
    }

    pub fn on_press_maybe(self, message: Option<Message>) -> Self {
        match message {
            Some(message) => self.on_press(message),
            None => self,
        }
    }

    /// A name that stays the same between redraws. The ring follows it
    /// instead of the message, which suits a button whose message carries
    /// data that changes, or two buttons that send the same message.
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn style(mut self, style: impl Fn(&Theme, Status) -> Style + 'a) -> Self {
        self.inner = self.inner.style(style);
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.inner = self.inner.padding(padding);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.inner = self.inner.width(width);
        self
    }

    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.inner = self.inner.height(height);
        self
    }
}

/// Sent just before a button's own stop, so an operation can tell a button
/// from a text box (see `shortcuts`).
pub struct IsButton;

/// Lets tests compare the enabled buttons with the actual focus stops.
#[cfg(test)]
pub struct EnabledButton;

#[derive(Default)]
struct State {
    focused: bool,
    /// Which button the ring belongs to (its message), taken when Tab walks
    /// the screen. The tree keeps this state by position, so when the screen
    /// changes and another button takes the place, the ring must not follow.
    key: Option<String>,
}

impl operation::Focusable for State {
    fn is_focused(&self) -> bool {
        self.focused
    }
    fn focus(&mut self) {
        self.focused = true;
    }
    fn unfocus(&mut self) {
        self.focused = false;
    }
}

/// Whether a button in this part of the screen has the keyboard. Used by
/// controls that show only on hover, so Tab shows them too.
pub fn has_focus(tree: &Tree) -> bool {
    (tree.tag == tree::Tag::of::<State>() && tree.state.downcast_ref::<State>().focused)
        || tree.children.iter().any(has_focus)
}

struct Focus<'a> {
    child: Element<'a, Message>,
    press: Option<Message>,
    id: Option<String>,
}

impl Focus<'_> {
    fn key(&self) -> Option<String> {
        let press = self.press.as_ref()?;
        Some(self.id.clone().unwrap_or_else(|| format!("{press:?}")))
    }
}

impl iced::advanced::Widget<Message, Theme, Renderer> for Focus<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.child)]
    }
    fn diff(&self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<State>();
        // The ring stays only on the very button it was given to.
        if state.focused && state.key != self.key() {
            state.focused = false;
        }
        tree.diff_children(std::slice::from_ref(&self.child));
    }
    fn size(&self) -> Size<Length> {
        self.child.as_widget().size()
    }
    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &Limits) -> Node {
        self.child
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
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
        self.child.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
        if tree.state.downcast_ref::<State>().focused {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: layout.bounds().expand(sp::S2),
                    border: Border {
                        color: VIOLET,
                        width: sp::S2,
                        // The ring sits outside the button, so its corner is wider by the gap.
                        radius: (radius::MD + sp::S2).into(),
                    },
                    ..renderer::Quad::default()
                },
                iced::Color::TRANSPARENT,
            );
        }
    }
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        // Only a button that can be pressed is worth stopping on, and one
        // squeezed to nothing by a narrow row cannot be seen, so Tab skips it.
        let bounds = layout.bounds();
        #[cfg(test)]
        if self.press.is_some() {
            operation.custom(None, bounds, &mut EnabledButton);
        }
        if self.press.is_some() && bounds.width >= 1.0 && bounds.height >= 1.0 {
            let state = tree.state.downcast_mut::<State>();
            state.key = self.key();
            // Tells a listener the next stop is a button, not a text box.
            operation.custom(None, layout.bounds(), &mut IsButton);
            operation.focusable(None, layout.bounds(), state);
        }
        self.child
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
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
        let state = tree.state.downcast_mut::<State>();
        if state.focused {
            match event {
                Event::Keyboard(keyboard::Event::KeyPressed {
                    key:
                        keyboard::Key::Named(keyboard::key::Named::Enter | keyboard::key::Named::Space),
                    repeat: false,
                    modifiers,
                    ..
                    // Only a plain Enter or Space that no input took: Ctrl+Enter
                    // and the like belong to their own shortcuts.
                }) if modifiers.is_empty() && !shell.is_event_captured() => {
                    if let Some(message) = self.press.clone() {
                        shell.publish(message);
                        shell.capture_event();
                        return;
                    }
                }
                // A mouse click moves attention away from the keyboard.
                Event::Mouse(mouse::Event::ButtonPressed(_)) => state.focused = false,
                _ => {}
            }
        }
        self.child.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }
    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.child.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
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
        self.child.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a> From<Button<'a>> for Element<'a, Message> {
    fn from(button: Button<'a>) -> Self {
        Element::new(Focus {
            child: button.inner.into(),
            press: button.press,
            id: button.id,
        })
    }
}

/// `button::Status` and `button::Style` keep working beside the function.
/// Wraps a layer that sits under a popup. While `blocked`, Tab cannot reach
/// anything inside it, so the keyboard stays in the popup.
pub fn inert<'a>(
    content: Element<'a, Message>,
    blocked: bool,
    preserve_focus: bool,
) -> Element<'a, Message> {
    Element::new(Inert {
        child: content,
        blocked,
        preserve_focus,
    })
}

struct Inert<'a> {
    child: Element<'a, Message>,
    blocked: bool,
    preserve_focus: bool,
}

#[derive(Default)]
struct InertState {
    clearing_focus: bool,
    /// The cover just went up: every ring under it must go out.
    clear: bool,
}

/// Takes the ring off every button it meets.
struct Unfocus;

impl Operation for Unfocus {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }
    fn focusable(
        &mut self,
        _: Option<&iced::advanced::widget::Id>,
        _: Rectangle,
        state: &mut dyn operation::Focusable,
    ) {
        state.unfocus();
    }
}

/// Passes on what an operation does to scroll views (a `scroll_to`, a
/// `snap_to`) and hides everything else: focus, text boxes, texts and
/// custom state. So Tab and a focus request cannot reach a widget under a
/// popup, but the board under it still goes where the app sends it.
struct ScrollOnly<'b>(&'b mut dyn Operation);

impl Operation for ScrollOnly<'_> {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        self.0
            .traverse(&mut |inner| operate(&mut ScrollOnly(inner)));
    }
    fn scrollable(
        &mut self,
        id: Option<&iced::advanced::widget::Id>,
        bounds: Rectangle,
        content: Rectangle,
        translation: Vector,
        state: &mut dyn operation::Scrollable,
    ) {
        self.0.scrollable(id, bounds, content, translation, state);
    }
}

impl iced::advanced::Widget<Message, Theme, Renderer> for Inert<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<InertState>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(InertState::default())
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.child)]
    }
    fn diff(&self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<InertState>();
        // The palette borrows the keyboard. Keep the underlying focus and
        // cursor in the widget tree, including for inputs without an id.
        let clear_focus = self.blocked && !self.preserve_focus;
        state.clear = clear_focus && (!state.clearing_focus || state.clear);
        state.clearing_focus = clear_focus;
        tree.diff_children(std::slice::from_ref(&self.child));
    }
    fn size(&self) -> Size<Length> {
        self.child.as_widget().size()
    }
    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &Limits) -> Node {
        self.child
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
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
        self.child.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        let child = &mut tree.children[0];
        if self.blocked {
            // Only the keyboard is shut out. A scroll sent while a popup
            // is up must still move the board under it (#506).
            self.child
                .as_widget_mut()
                .operate(child, layout, renderer, &mut ScrollOnly(operation));
        } else {
            self.child
                .as_widget_mut()
                .operate(child, layout, renderer, operation);
        }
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
        if self.blocked {
            if std::mem::take(&mut tree.state.downcast_mut::<InertState>().clear) {
                self.child.as_widget_mut().operate(
                    &mut tree.children[0],
                    layout,
                    renderer,
                    &mut Unfocus,
                );
            }
            // Keep the modifiers in sync when Ctrl is released under the
            // palette. All typing, including IME commits, stays on top.
            if matches!(
                event,
                Event::Keyboard(
                    keyboard::Event::KeyPressed { .. } | keyboard::Event::KeyReleased { .. }
                ) | Event::InputMethod(_)
            ) {
                return;
            }
        }
        self.child.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }
    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.child.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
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
        self.child.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

pub mod button {
    pub use iced::widget::button::{Status, Style, text};
}
