//! Minimal reproduction: iced 0.14 `text_editor` draws the caret and the
//! selection in the wrong place for right-to-left text.
//!
//! Run with an optional argument (`arabic`, `select`, `mixed`) to choose which
//! editor has focus; only the focused one draws its caret and selection.
//!
//! Three editors, set up in code at start (no mouse or keyboard needed):
//!   1. Arabic, caret moved to the end of the text.
//!   2. Arabic + English, everything selected.
//!   3. Arabic + English, caret moved to the end of the text.
use iced::widget::{column, text, text_editor};
use iced::{Element, Size, Task};

const ARABIC: &str = "مرحبا بالعالم، هذا اختبار";
const MIXED: &str = "مرحبا Rust 123 بالعالم";

struct App {
    caret_arabic: text_editor::Content,
    select_mixed: text_editor::Content,
    caret_mixed: text_editor::Content,
}

#[derive(Debug, Clone)]
enum Message {
    Edit(usize, text_editor::Action),
}

fn editor_with(text: &str, action: text_editor::Action) -> text_editor::Content {
    let mut content = text_editor::Content::with_text(text);
    content.perform(action);
    content
}

fn boot() -> (App, Task<Message>) {
    use text_editor::{Action, Motion};
    let app = App {
        caret_arabic: editor_with(ARABIC, Action::Move(Motion::DocumentEnd)),
        select_mixed: editor_with(MIXED, Action::SelectAll),
        caret_mixed: editor_with(MIXED, Action::Move(Motion::DocumentEnd)),
    };
    // Only the focused editor draws its caret/selection. Pick it on the
    // command line: `arabic`, `select` or `mixed` (default `mixed`).
    let focus = std::env::args().nth(1).unwrap_or_else(|| "mixed".into());
    (app, iced::widget::operation::focus(focus))
}

fn update(app: &mut App, message: Message) -> Task<Message> {
    let Message::Edit(which, action) = message;
    match which {
        0 => app.caret_arabic.perform(action),
        1 => app.select_mixed.perform(action),
        _ => app.caret_mixed.perform(action),
    }
    Task::none()
}

fn view(app: &App) -> Element<'_, Message> {
    column![
        text("1. Arabic, caret at the end of the text"),
        text_editor(&app.caret_arabic).id("arabic").on_action(|a| Message::Edit(0, a)),
        text("2. Arabic + English, all selected"),
        text_editor(&app.select_mixed).id("select").on_action(|a| Message::Edit(1, a)),
        text("3. Arabic + English, caret at the end of the text"),
        text_editor(&app.caret_mixed).id("mixed").on_action(|a| Message::Edit(2, a)),
    ]
    .spacing(10)
    .padding(20)
    .into()
}

fn main() -> iced::Result {
    iced::application(boot, update, view)
        .window_size(Size::new(520.0, 420.0))
        .run()
}
