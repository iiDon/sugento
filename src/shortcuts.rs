//! Keyboard shortcuts and the list that shows them. A shortcut is Ctrl on
//! Windows and Linux, Cmd on a Mac, plus one key. None of them is a key a
//! text box uses, and none fires while a text box has the keyboard or while a
//! popup is open, except the command palette (Ctrl+K) and the jump to the
//! next thing that needs you (Ctrl+J): those work from anywhere. The chat
//! search (Ctrl+F) works while typing too, as the chat box usually has the
//! keyboard.

use iced::advanced::layout::{Layout, Limits, Node};
use iced::advanced::widget::{Operation, Tree, operation, tree};
use iced::advanced::{Clipboard, Shell, mouse, overlay, renderer};
use iced::keyboard::{self, Key, key::Named};
use iced::widget::{center, column, container, mouse_area, opaque, row, text};
use iced::{Element, Event, Length, Rectangle, Renderer, Size, Theme, Vector};

use crate::Message;
use crate::focus::{IsButton, button};
use crate::style::{BG, LINE, MUTED, PANEL, alpha, bold, ghost, panel, radius, sp, text_size};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    NewProject,
    Settings,
    Boards,
    Plan,
    Help,
    /// Open or close the command palette.
    Palette,
    /// Go to the next thing that needs the user.
    Next,
    /// Search the open chat.
    Find,
}

impl Shortcut {
    /// The shortcut a key press makes, if any. The letter on the key is
    /// used when it is a plain ASCII one; on another layout (Arabic, Greek,
    /// Russian...) the key's place on the keyboard is used instead, so the
    /// shortcuts stay where a Latin keyboard has them.
    pub fn of(
        key: &Key,
        physical: keyboard::key::Physical,
        modifiers: keyboard::Modifiers,
    ) -> Option<Self> {
        use keyboard::key::{Code, Physical};
        if matches!(key, Key::Named(Named::F1)) && modifiers.is_empty() {
            return Some(Self::Help);
        }
        // AltGr arrives as Ctrl+Alt: that is typing a character, not a shortcut.
        if modifiers != keyboard::Modifiers::COMMAND {
            return None;
        }
        let logical = match key {
            Key::Character(c) if c.is_ascii() => Some(c.to_lowercase()),
            _ => None,
        };
        let place = match (&logical, physical) {
            (Some(c), _) => c.clone(),
            (None, Physical::Code(Code::KeyN)) => "n".to_owned(),
            (None, Physical::Code(Code::Comma)) => ",".to_owned(),
            (None, Physical::Code(Code::Digit1)) => "1".to_owned(),
            (None, Physical::Code(Code::Digit2)) => "2".to_owned(),
            (None, Physical::Code(Code::Slash)) => "/".to_owned(),
            (None, Physical::Code(Code::KeyK)) => "k".to_owned(),
            (None, Physical::Code(Code::KeyJ)) => "j".to_owned(),
            (None, Physical::Code(Code::KeyF)) => "f".to_owned(),
            _ => return None,
        };
        match place.as_str() {
            "n" => Some(Self::NewProject),
            "," => Some(Self::Settings),
            "1" => Some(Self::Boards),
            "2" => Some(Self::Plan),
            "/" => Some(Self::Help),
            "k" => Some(Self::Palette),
            "j" => Some(Self::Next),
            "f" => Some(Self::Find),
            _ => None,
        }
    }

    /// Works while a text box has the keyboard and over a popup: the chat
    /// box usually has the keyboard, and neither key is one it uses.
    pub fn anywhere(self) -> bool {
        matches!(self, Self::Palette | Self::Next)
    }

    /// Works while a text box has the keyboard, but not over a popup: the
    /// keys of the chat itself.
    pub fn while_typing(self) -> bool {
        self.anywhere() || self == Self::Find
    }
}

/// Ctrl, or Cmd on a Mac.
pub(crate) fn modifier() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    }
}

/// The keys of a shortcut, as they read on hover: "Ctrl+1".
pub fn keys(shortcut: Shortcut) -> String {
    let m = modifier();
    match shortcut {
        Shortcut::NewProject => format!("{m}+N"),
        Shortcut::Settings => format!("{m}+,"),
        Shortcut::Boards => format!("{m}+1"),
        Shortcut::Plan => format!("{m}+2"),
        Shortcut::Help => "F1".to_owned(),
        Shortcut::Palette => format!("{m}+K"),
        Shortcut::Next => format!("{m}+J"),
        Shortcut::Find => format!("{m}+F"),
    }
}

/// Every shortcut, as (keys, what it does).
pub fn list() -> Vec<(String, &'static str)> {
    let m = modifier();
    vec![
        (
            keys(Shortcut::Palette),
            "Find a project, task, agent or action",
        ),
        (keys(Shortcut::Next), "Go to the next thing that needs you"),
        (keys(Shortcut::NewProject), "New project"),
        (keys(Shortcut::Settings), "Open or close the settings"),
        (keys(Shortcut::Boards), "Show the boards"),
        (keys(Shortcut::Plan), "Show the plan and issues"),
        // Zoom is Ctrl on every system, a Mac included.
        ("Ctrl++ / Ctrl+-".to_owned(), "Zoom in / out"),
        ("F1 or ".to_owned() + m + "+/", "Show or hide this list"),
        (
            "Tab / Shift+Tab".to_owned(),
            "Move to the next / previous control",
        ),
        (
            "Enter or Space".to_owned(),
            "Press the control with the ring",
        ),
        ("Esc".to_owned(), "Close what is open on top"),
        (format!("{m}+R"), crate::words::QUOTE_HELP),
        (keys(Shortcut::Find), crate::words::SEARCH_HELP),
    ]
}

/// The popup that lists the shortcuts.
pub fn view<'a>() -> Element<'a, Message> {
    let mut rows = iced::widget::Column::new().spacing(sp::S10);
    for (keys, what) in list() {
        rows = rows.push(
            row![
                container(text(keys).size(text_size::LABEL).font(bold())).width(190),
                text(what).size(text_size::LABEL).color(MUTED),
            ]
            .spacing(sp::S12),
        );
    }
    let card = container(
        column![
            row![
                text("Keyboard shortcuts")
                    .size(text_size::SUBHEAD)
                    .font(bold())
                    .width(Length::Fill),
                button(text("Close").size(text_size::LABEL))
                    .padding(sp::BUTTON_SM)
                    .style(ghost(true))
                    .on_press(Message::Help),
            ]
            .align_y(iced::Center),
            rows,
        ]
        .spacing(sp::BLOCK),
    )
    .padding(sp::SHEET)
    .width(480)
    .style(panel(PANEL, LINE, radius::XL));
    let scrim = container(center(opaque(card)))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: Some(iced::Background::Color(BG.scale_alpha(alpha::BAR))),
            ..container::Style::default()
        });
    opaque(mouse_area(scrim).on_press(Message::Help)).into()
}

/// Wraps the whole screen. A shortcut that nothing under it took is turned
/// into a message, unless `blocked` (a popup is open) or a text box holds the
/// keyboard.
pub fn listen<'a>(content: Element<'a, Message>, blocked: bool) -> Element<'a, Message> {
    Element::new(Listen {
        child: content,
        blocked,
    })
}

struct Listen<'a> {
    child: Element<'a, Message>,
    blocked: bool,
}

/// Finds out if a focused stop that is not a button (a text box) exists.
#[derive(Default)]
struct Typing {
    next_is_button: bool,
    found: bool,
}

impl Operation for Typing {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }
    fn custom(
        &mut self,
        _: Option<&iced::advanced::widget::Id>,
        _: Rectangle,
        state: &mut dyn std::any::Any,
    ) {
        if state.is::<IsButton>() {
            self.next_is_button = true;
        }
    }
    fn focusable(
        &mut self,
        _: Option<&iced::advanced::widget::Id>,
        _: Rectangle,
        state: &mut dyn operation::Focusable,
    ) {
        if std::mem::take(&mut self.next_is_button) {
            return;
        }
        if state.is_focused() {
            self.found = true;
        }
    }
}

impl iced::advanced::Widget<Message, Theme, Renderer> for Listen<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }
    fn state(&self) -> tree::State {
        tree::State::None
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.child)]
    }
    fn diff(&self, tree: &mut Tree) {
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
        // Some platforms also supply printable text for a command chord.
        // Route just these two exact chords before an editor can insert it.
        let pressed = match event {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                physical_key,
                modifiers,
                repeat,
                ..
            }) => Shortcut::of(key, *physical_key, *modifiers).map(|s| (s, *repeat)),
            _ => None,
        };
        if let Some((shortcut, repeat)) = pressed
            && shortcut.while_typing()
            && !shell.is_event_captured()
        {
            if !repeat {
                shell.publish(Message::Shortcut(shortcut));
            }
            shell.capture_event();
            return;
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
        let Some((shortcut, false)) = pressed else {
            return;
        };
        // The list may always be closed again; the rest wait for the popup.
        if shell.is_event_captured() || (self.blocked && shortcut != Shortcut::Help) {
            return;
        }
        let mut typing = Typing::default();
        self.child
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, &mut typing);
        if typing.found {
            return;
        }
        shell.publish(Message::Shortcut(shortcut));
        shell.capture_event();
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
