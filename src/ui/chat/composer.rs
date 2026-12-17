//! The message box of the chat: the ghost suggestion, the attached images, the
//! words being written, and Stop and Send.
//!
//! Enter sends (while the agent works, that steers it), Shift+Enter starts a
//! new line, Up and Down bring back what was said before, Escape twice stops.
//! Ctrl+R quotes the agent's last reply (again: the one before), and
//! Backspace in an empty box takes the quote out.

use crate::focus::button;
use iced::keyboard::{Key, key::Named};
use iced::widget::text_editor::{Binding, Content, KeyPress};
use iced::widget::{Row, center, column, container, image, row, space, text};
use iced::{Center, Color, Fill};

use crate::icons::{Icon, icon};
use crate::model::{Agent, Role, Who};
use crate::paste::{self, PastedImage};
use crate::question;
use crate::style::{BG, CARD, LINE, MUTED, ORANGE, RED, SMALL, TEXT, VIOLET, ghost, panel, solid};
use crate::style::{INK, alpha, icon_size, radius, sp, text_size};
use crate::ui::{El, labeled};
use crate::words;
use crate::{App, HeldAct, Message};

/// What the user said to this agent, the newest first, each only once.
fn said(agent: &Agent) -> Vec<&str> {
    let mut said: Vec<&str> = Vec::new();
    for entry in agent.transcript.iter().rev() {
        if entry.who == Who::User && !said.contains(&entry.text.as_str()) {
            said.push(&entry.text);
        }
    }
    said
}

/// The words for the box after Up (`older`) or Down, when `now` is in it.
/// `None` leaves the box alone: only an empty box, or one that holds an older
/// message as it was, is replaced.
pub fn recall(agent: &Agent, now: &str, older: bool) -> Option<String> {
    let said = said(agent);
    let at = said.iter().position(|&words| words == now);
    let next = match (at, older) {
        (None, true) if now.is_empty() => Some(0),
        (Some(at), true) => Some(at + 1),
        (Some(0), false) => return Some(String::new()),
        (Some(at), false) => Some(at - 1),
        (None, _) => None,
    };
    next.and_then(|at| said.get(at))
        .map(|&words| words.to_owned())
}

/// Whether the cursor is where Up or Down has no line left to go to, or at the
/// very end, where a recalled message leaves it.
fn at_edge(editor: &Content, older: bool) -> bool {
    let cursor = editor.cursor();
    if cursor.selection.is_some() {
        return false;
    }
    let line = cursor.position.line;
    let last = editor.line_count().saturating_sub(1);
    let at_end = line == last
        && editor
            .line(line)
            .is_some_and(|end| cursor.position.column == end.text.len());
    if older {
        line == 0 || at_end
    } else {
        line == last
    }
}

/// The keys of the message box: Tab takes the ghost text, Enter sends, a paste is handled by the app, so
/// an image can be attached, and Up or Down may recall. Ctrl+R quotes a reply;
/// Backspace takes the quote out when `unquote` (a quote and an empty box).
/// Every other key does its usual job.
fn keys(
    press: KeyPress,
    busy: bool,
    ghost: Option<&str>,
    unquote: bool,
    recalls: impl Fn(bool) -> bool,
) -> Option<Binding<Message>> {
    // iced also calls custom bindings on an unfocused editor.
    if !matches!(
        press.status,
        iced::widget::text_editor::Status::Focused { .. }
    ) {
        return None;
    }
    let plain = press.modifiers.is_empty();
    if is_reply_key(&press) {
        return Some(Binding::Custom(Message::QuoteReply));
    }
    match press.key {
        Key::Named(Named::Backspace) if plain && unquote => {
            return Some(Binding::Custom(Message::RemoveQuote));
        }
        // Tab takes the ghost text of an empty box. Any other time it is left
        // alone, so it moves the keyboard focus on (see `focus.rs`).
        Key::Named(Named::Tab) if plain && ghost.is_some() => {
            return ghost.map(|words| Binding::Custom(Message::Input(words.to_owned())));
        }
        // While the agent works, Ctrl+Enter holds the message instead of steering.
        Key::Named(Named::Enter) if busy && press.modifiers.control() => {
            return Some(Binding::Custom(Message::Hold));
        }
        Key::Named(Named::Enter) if !press.modifiers.shift() => {
            return Some(Binding::Custom(Message::Send));
        }
        Key::Named(Named::ArrowUp) if plain && recalls(true) => {
            return Some(Binding::Custom(Message::Recall(true)));
        }
        Key::Named(Named::ArrowDown) if plain && recalls(false) => {
            return Some(Binding::Custom(Message::Recall(false)));
        }
        _ => {}
    }
    match Binding::from_key_press(press) {
        Some(Binding::Paste) => Some(Binding::Custom(Message::PasteKey)),
        other => other,
    }
}

/// Ctrl+R (Cmd+R on a Mac). On another layout (Arabic, Greek...) the key's
/// place on the keyboard counts, as for the other shortcuts.
fn is_reply_key(press: &KeyPress) -> bool {
    use iced::keyboard::key::{Code, Physical};
    if press.modifiers != iced::keyboard::Modifiers::COMMAND {
        return false;
    }
    match &press.key {
        Key::Character(c) if c.is_ascii() => c.eq_ignore_ascii_case("r"),
        Key::Character(_) => press.physical_key == Physical::Code(Code::KeyR),
        // Dead keys and IME processing events belong to the input method.
        _ => false,
    }
}

/// One chip per image in the message box, with a small picture of it and a
/// button to remove it.
fn chips<'a>(images: &'a [PastedImage]) -> El<'a> {
    let chips = Row::with_children(images.iter().enumerate().map(|(index, pasted)| {
        let remove = button(center(icon(Icon::Close, icon_size::XS, MUTED)))
            .width(20)
            .height(20)
            .padding(0)
            .style(ghost(true))
            .on_press(Message::RemoveImage(index));
        container(
            row![
                image(pasted.thumb.clone()).width(36).height(36),
                text(paste::label(index + 1, pasted))
                    .size(text_size::CAPTION)
                    .color(TEXT),
                remove,
            ]
            .spacing(sp::S8)
            .align_y(Center),
        )
        .padding([sp::S4, sp::S6])
        .style(panel(CARD, LINE, radius::MD))
        .into()
    }))
    .spacing(sp::S6);
    chips.wrap().into()
}

/// The quoted words above the message box: a bar, the start of the words, and
/// a button to remove them.
fn quote_chip<'a>(words: &str) -> El<'a> {
    let remove = button(center(icon(Icon::Close, icon_size::XS, MUTED)))
        .width(20)
        .height(20)
        .padding(0)
        .style(ghost(true))
        .on_press(Message::RemoveQuote);
    let cut = crate::quote::is_cut(words);
    container(
        row![
            super::message::bar(),
            text(super::message::excerpt(words))
                .size(text_size::CAPTION)
                .color(MUTED)
                .width(Fill)
                .shaping(text::Shaping::Advanced),
            text(if cut { "cut when sent" } else { "" })
                .size(text_size::CAPTION)
                .color(ORANGE),
            remove,
        ]
        .spacing(sp::S8)
        .height(iced::Shrink)
        .align_y(Center),
    )
    .padding([sp::S4, sp::S6])
    .style(panel(CARD, LINE, radius::MD))
    .into()
}

/// The held messages, one small card each: Steer sends it now, interrupting;
/// after a failed turn they wait and one Resume sends them all.
fn held<'a>(agent: &'a Agent) -> El<'a> {
    let failed = !agent.error.is_empty();
    let mut cards = column![].spacing(sp::S6);
    for held in &agent.held {
        let act = |label: &'static str, what| {
            button(text(label).size(text_size::CAPTION).color(MUTED))
                .padding([sp::S4, sp::S8])
                .style(ghost(true))
                .on_press(Message::Held(agent.id, held.id, what))
        };
        // A quote on top is not shown as raw `> ` lines.
        let (quote, rest) = crate::quote::split_quote(&held.text);
        let preview = match (rest.lines().next(), &quote) {
            (Some(line), _) => line.to_owned(),
            (None, Some(words)) => words.lines().next().unwrap_or("").to_owned(),
            (None, None) => String::new(),
        };
        let count = held.images.len();
        let mut line =
            row![text(preview).size(text_size::LABEL).color(TEXT).width(Fill)].spacing(sp::S6);
        if count > 0 {
            let note = if count == 1 {
                "1 image".to_owned()
            } else {
                format!("{count} images")
            };
            line = line.push(text(note).size(SMALL).color(MUTED));
        }
        cards = cards.push(
            container(
                line.push(act("Send now", HeldAct::Steer))
                    .push(act("Edit", HeldAct::Edit))
                    .push(act("Delete", HeldAct::Delete))
                    .spacing(sp::S4)
                    .align_y(Center),
            )
            .padding(sp::BUTTON_SM)
            .style(panel(CARD, LINE, radius::MD)),
        );
    }
    if !agent.busy {
        let first = agent.held.first().map_or(0, |h| h.id);
        cards = cards.push(
            row![
                text(if agent.stopped_by_user {
                    "Paused: you stopped the agent."
                } else if failed {
                    "Paused: the last turn failed."
                } else {
                    "Waiting for you."
                })
                .size(SMALL)
                .color(ORANGE),
                space::horizontal(),
                button(text("Resume").size(text_size::CAPTION))
                    .padding(sp::BUTTON_SM)
                    .style(ghost(true))
                    .on_press(Message::Held(agent.id, first, HeldAct::Resume)),
            ]
            .align_y(Center),
        );
    }
    cards.into()
}

/// While the user types "@" in General: the cards whose name fits, to pick.
fn mention_picker<'a>(app: &'a App, is_chief: bool) -> El<'a> {
    let none = || iced::widget::Space::new().into();
    if !is_chief || app.open_thread() != crate::model::Thread::General {
        return none();
    }
    let Some(project) = app.project() else {
        return none();
    };
    let Some((at, typed)) = crate::model::mention_typed(&app.input) else {
        return none();
    };
    let cards = project.cards_matching(typed, 5);
    if cards.is_empty() {
        return none();
    }
    let before = &app.input[..at];
    let buttons = cards.into_iter().map(|(_, title)| {
        let title = crate::card_design::clean(&title);
        let chosen = format!("{before}@{title} ");
        button(text(crate::ui::cut_title(&title, 36).into_owned()).size(text_size::CAPTION))
            .padding(sp::BUTTON_SM)
            .style(ghost(true))
            .on_press(Message::Input(chosen))
            .into()
    });
    Row::with_children(buttons).spacing(sp::S6).wrap().into()
}

/// What the empty box suggests: the agent's own `suggest`, shown in the
/// thread it was made for; else, in the orchestrator's chat, "What needs me?"
/// while something waits for the user. `None` otherwise (and once the user
/// writes, attaches an image or has a question to answer), so Tab keeps
/// moving the keyboard focus.
pub fn suggestion_for<'a>(app: &App, agent: &'a Agent) -> Option<&'a str> {
    if !app.input.is_empty() || !app.images.is_empty() || question::pending(agent).is_some() {
        return None;
    }
    // A suggestion for another thread is not shown here; the fallback is.
    if let Some((thread, words)) = &agent.suggestion
        && *thread == app.open_thread()
    {
        return Some(words.as_str());
    }
    let waiting = app
        .project()
        .is_some_and(|p| crate::status::needs_you_count(p, None) > 0);
    (agent.role == Role::Chief && waiting).then_some("What needs me?")
}

pub fn view<'a>(app: &'a App, agent: &'a Agent) -> El<'a> {
    let is_chief = agent.role == Role::Chief;
    let hint = match agent.role {
        Role::Chief => "Tell the orchestrator what to build…",
        Role::Lead { .. } => "Message this team lead…",
        Role::Worker { .. } => "Message this worker…",
    };
    // The ghost text: what the agent proposed, or else a question from the
    // board. Only an empty box shows it.
    let hint_ghost: Option<&'a str> = suggestion_for(app, agent);
    let quoted = app.quote_here().is_some();
    let unquote = quoted && app.input.is_empty();
    // Stop and Send sit inside the box.
    let editor = iced::widget::text_editor(&app.editor)
        .id(crate::focus::COMPOSER)
        .placeholder(match (question::pending(agent), hint_ghost) {
            (Some(_), _) => "Type your answer…",
            (None, Some(words)) => words,
            (None, None) => hint,
        })
        .on_action(Message::Edit)
        .key_binding(move |press| {
            keys(press, agent.busy, hint_ghost, unquote, |older| {
                at_edge(&app.editor, older) && recall(agent, &app.input, older).is_some()
            })
        })
        .padding(sp::S4)
        .size(text_size::BODY)
        .style(|theme, status| {
            let mut look = iced::widget::text_editor::default(theme, status);
            look.background = iced::Background::Color(Color::TRANSPARENT);
            look.border = iced::Border::default();
            look.placeholder = MUTED;
            look.value = TEXT;
            look
        });
    let (tips, ink) = if unquote && !agent.busy {
        (crate::words::quote_keys(), MUTED)
    } else if hint_ghost.is_some() && !agent.busy {
        ("Tab takes the suggestion  ·  Enter sends".to_owned(), MUTED)
    } else if !agent.busy {
        ("Enter sends  ·  Shift+Enter: new line".to_owned(), MUTED)
    } else if app.stop_armed(agent.id) {
        ("Press Esc again to stop".to_owned(), ORANGE)
    } else if app.has_live_turn(agent.id) {
        (crate::words::LIVE_KEYS.to_owned(), MUTED)
    } else {
        (crate::words::BUSY_KEYS.to_owned(), MUTED)
    };
    let mut buttons = row![text(tips).size(SMALL).color(ink), space::horizontal()]
        .spacing(sp::S8)
        .align_y(Center);
    if agent.busy {
        buttons = buttons.push(
            button(labeled(Icon::Stop, "Stop", RED))
                .padding([sp::S6, sp::S10])
                .style(ghost(true))
                .on_press(Message::Stop(agent.id)),
        );
    }
    let can_send = !app.input.trim().is_empty() || !app.images.is_empty();
    buttons = buttons.push(
        button(center(icon(
            Icon::Send,
            icon_size::MD,
            if can_send { INK } else { MUTED },
        )))
        .width(34)
        .height(34)
        .padding(0)
        .style(solid(VIOLET))
        .on_press_maybe(can_send.then_some(Message::Send)),
    );
    if agent.busy && can_send {
        let queue = button(text("Queue").size(text_size::CAPTION))
            .padding([sp::S6, sp::S10])
            .style(ghost(true))
            .on_press(Message::Hold);
        buttons = buttons.push(
            iced::widget::tooltip(
                queue,
                container(
                    text("Hold it until the agent is done (Ctrl+Enter)")
                        .size(text_size::CAPTION)
                        .color(TEXT),
                )
                .padding(sp::BUTTON_SM)
                .style(panel(CARD, LINE, radius::MD)),
                iced::widget::tooltip::Position::Top,
            )
            .gap(sp::S6),
        );
    }
    let mut writing = column![].spacing(sp::S8);
    if let Some(words) = app.quote_here() {
        writing = writing.push(quote_chip(words));
    }
    if !app.images.is_empty() {
        writing = writing.push(chips(&app.images));
    }
    let edge = if can_send {
        VIOLET.scale_alpha(alpha::BAR)
    } else {
        LINE
    };
    writing = writing.push(container(editor).max_height(170).clip(true));
    // Below the editor, so the note coming and going never moves the editor
    // in the widget tree (it would lose focus on every Ctrl+V).
    if app.adding_images > 0 {
        writing = writing.push(
            text(words::ADDING_IMAGE)
                .size(text_size::CAPTION)
                .color(MUTED),
        );
    }
    let composer = container(writing.push(buttons))
        .width(Fill)
        .padding(sp::S10)
        .style(panel(BG, edge, radius::LG));
    let picker = mention_picker(app, is_chief);
    let mut all = column![].spacing(sp::S10);
    if !agent.held.is_empty() {
        all = all.push(held(agent));
    }
    all.push(picker).push(composer).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelSpec;
    use iced::keyboard::Modifiers;
    use iced::keyboard::key::{Code, Physical};
    use iced::widget::text_editor::Status;

    /// A key press in the focused message box.
    fn press(key: Key, code: Code, modifiers: Modifiers, text: &str) -> KeyPress {
        KeyPress {
            key: key.clone(),
            modified_key: key,
            physical_key: Physical::Code(code),
            modifiers,
            text: Some(text.into()),
            status: Status::Focused { is_hovered: false },
        }
    }

    fn v(modifiers: Modifiers, text: &str) -> KeyPress {
        press(Key::Character("v".into()), Code::KeyV, modifiers, text)
    }

    fn enter(modifiers: Modifiers) -> KeyPress {
        press(Key::Named(Named::Enter), Code::Enter, modifiers, "\r")
    }

    fn up() -> KeyPress {
        let arrow = press(
            Key::Named(Named::ArrowUp),
            Code::ArrowUp,
            Modifiers::empty(),
            "",
        );
        KeyPress {
            text: None,
            ..arrow
        }
    }

    fn pressed(key: KeyPress) -> Option<Binding<Message>> {
        keys(key, false, None, false, |_| false)
    }

    fn pressed_while_busy(key: KeyPress) -> Option<Binding<Message>> {
        keys(key, true, None, false, |_| false)
    }

    fn tab() -> KeyPress {
        press(Key::Named(Named::Tab), Code::Tab, Modifiers::empty(), "\t")
    }

    #[test]
    fn tab_takes_the_ghost_text_only_when_there_is_one() {
        let taken = keys(tab(), false, Some("Go on"), false, |_| false);
        assert!(matches!(taken, Some(Binding::Custom(Message::Input(t))) if t == "Go on"));
        // No ghost text: the key is not ours, so it moves the focus on.
        assert!(!matches!(
            keys(tab(), false, None, false, |_| false),
            Some(Binding::Custom(_))
        ));
        // Shift+Tab always walks the focus back.
        let back = press(Key::Named(Named::Tab), Code::Tab, Modifiers::SHIFT, "");
        assert!(!matches!(
            keys(back, false, Some("Go on"), false, |_| false),
            Some(Binding::Custom(_))
        ));
    }

    #[test]
    fn ctrl_enter_holds_only_while_the_agent_works() {
        assert!(matches!(
            pressed_while_busy(enter(Modifiers::CTRL)),
            Some(Binding::Custom(Message::Hold))
        ));
        assert!(matches!(
            pressed(enter(Modifiers::CTRL)),
            Some(Binding::Custom(Message::Send))
        ));
    }

    #[test]
    fn ctrl_r_quotes_a_reply_and_backspace_takes_the_quote_out() {
        let r = |modifiers, code| press(Key::Character("r".into()), code, modifiers, "r");
        let binding = pressed(r(Modifiers::COMMAND, Code::KeyR));
        assert!(matches!(
            binding,
            Some(Binding::Custom(Message::QuoteReply))
        ));
        assert!(matches!(
            pressed(r(Modifiers::empty(), Code::KeyR)),
            Some(Binding::Insert('r'))
        ));
        for key in [
            r(Modifiers::COMMAND | Modifiers::ALT, Code::KeyR),
            r(Modifiers::COMMAND | Modifiers::SHIFT, Code::KeyR),
            press(Key::Unidentified, Code::KeyR, Modifiers::COMMAND, ""),
        ] {
            assert!(!matches!(pressed(key), Some(Binding::Custom(_))));
        }
        // On an Arabic layout the key's place counts.
        let arabic = press(
            Key::Character("ق".into()),
            Code::KeyR,
            Modifiers::COMMAND,
            "ق",
        );
        assert!(matches!(
            pressed(arabic),
            Some(Binding::Custom(Message::QuoteReply))
        ));
        let back = || {
            press(
                Key::Named(Named::Backspace),
                Code::Backspace,
                Modifiers::empty(),
                "",
            )
        };
        assert!(matches!(
            keys(back(), false, None, true, |_| false),
            Some(Binding::Custom(Message::RemoveQuote))
        ));
        assert!(matches!(pressed(back()), Some(Binding::Backspace)));
    }

    #[test]
    fn ctrl_v_asks_for_a_paste() {
        // Windows sends a control character as the text of Ctrl+V.
        let binding = pressed(v(Modifiers::COMMAND, "\u{16}"));
        assert!(matches!(binding, Some(Binding::Custom(Message::PasteKey))));
    }

    #[test]
    fn plain_v_is_typed() {
        let binding = pressed(v(Modifiers::empty(), "v"));
        assert!(matches!(binding, Some(Binding::Insert('v'))));
    }

    #[test]
    fn enter_and_ctrl_enter_send_and_shift_enter_does_not() {
        for modifiers in [Modifiers::empty(), Modifiers::COMMAND] {
            let binding = pressed(enter(modifiers));
            assert!(matches!(binding, Some(Binding::Custom(Message::Send))));
        }
        let binding = pressed(enter(Modifiers::SHIFT));
        assert!(matches!(binding, Some(Binding::Enter)));
    }

    #[test]
    fn up_recalls_only_when_it_may() {
        let binding = keys(up(), false, None, false, |older| older);
        assert!(matches!(
            binding,
            Some(Binding::Custom(Message::Recall(true)))
        ));
        assert!(matches!(pressed(up()), Some(Binding::Move(_))));
    }

    #[test]
    fn up_and_down_walk_what_the_user_said() {
        let spec = ModelSpec::parse("claude:haiku").unwrap();
        let mut agent = Agent::new(1, "chief".into(), Role::Chief, spec, Default::default());
        assert_eq!(recall(&agent, "", true), None);
        for (who, words) in [
            (Who::User, "first"),
            (Who::Agent, "reply"),
            (Who::User, "second"),
            (Who::User, "first"),
        ] {
            agent.push(who, words);
        }
        let step = |now: &str, older| recall(&agent, now, older);
        assert_eq!(step("", true).as_deref(), Some("first"));
        assert_eq!(step("first", true).as_deref(), Some("second"));
        // The oldest stays, and what was typed is never thrown away.
        assert_eq!(step("second", true), None);
        assert_eq!(step("half typed", true), None);
        assert_eq!(step("second", false).as_deref(), Some("first"));
        assert_eq!(step("first", false).as_deref(), Some(""));
        assert_eq!(step("", false), None);
    }

    #[test]
    fn the_edge_is_found_in_arabic_too() {
        use iced::widget::text_editor::{Action, Motion};
        // The cursor's column and a line's length are both in bytes.
        let mut editor = Content::with_text("مرحبا\nسطر ثان");
        editor.perform(Action::Move(Motion::DocumentEnd));
        assert!(at_edge(&editor, true) && at_edge(&editor, false));
        // Right-to-left words: back is to the right.
        editor.perform(Action::Move(Motion::Right));
        assert!(!at_edge(&editor, true));
    }

    #[test]
    fn up_inside_a_message_only_moves() {
        use iced::widget::text_editor::{Action, Motion};
        let mut editor = Content::with_text("one\ntwo\nthree");
        editor.perform(Action::Move(Motion::DocumentEnd));
        assert!(at_edge(&editor, true) && at_edge(&editor, false));
        editor.perform(Action::Move(Motion::Up));
        assert!(!at_edge(&editor, true) && !at_edge(&editor, false));
        editor.perform(Action::Move(Motion::Up));
        assert!(at_edge(&editor, true) && !at_edge(&editor, false));
    }
}
