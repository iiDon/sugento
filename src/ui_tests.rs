//! Click tests that run headless: the real screen is built in memory, the
//! clicks and keys go to it and not to the desktop, and no window opens.
//! The data folder is a temporary one (see `test_app`), no agent starts and
//! there is no network.

use crate::tests::test_app;
use crate::{App, Message, demo, model};
use iced::keyboard::{Key, key::Named};
use iced_test::Simulator;

/// Runs `steps` on the current screen as one person would, then gives every
/// message it made to the app, like the real window does.
fn interact(app: &mut App, steps: impl FnOnce(&mut Simulator<'_, Message>)) {
    // The software drawer works on every machine, with or without a GPU.
    // SAFETY: set before the first screen is built; the value never changes.
    static BACKEND: std::sync::Once = std::sync::Once::new();
    BACKEND.call_once(|| unsafe { std::env::set_var("ICED_TEST_BACKEND", "tiny-skia") });
    let messages: Vec<Message> = {
        let mut screen = Simulator::new(app.view());
        steps(&mut screen);
        screen.into_messages().collect()
    };
    for message in messages {
        let _ = app.update(message);
    }
}

fn names(app: &App) -> Vec<String> {
    app.state.projects[0]
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect()
}

#[test]
fn a_column_is_added_by_hand_and_renamed() {
    let mut app = test_app();
    app.state = demo::state();
    app.state.current = Some(0);
    let before = names(&app);
    assert!(!before.contains(&"New column".to_owned()));

    // Settings, the Board page.
    let _ = app.update(Message::OpenSettings);
    interact(&mut app, |screen| {
        screen.click("Board").expect("the Board page button");
    });
    assert_eq!(app.settings.as_ref().unwrap().page, 2);

    // "Add a column for: Work".
    interact(&mut app, |screen| {
        screen.click("Work").expect("the Work button");
    });
    let added = names(&app);
    assert_eq!(added.len(), before.len() + 1);
    assert!(added.contains(&"New column".to_owned()));
    let column = app.state.projects[0]
        .columns
        .iter()
        .find(|c| c.name == "New column")
        .unwrap();
    assert_eq!(column.kind, model::Kind::Working);
    assert!(column.by_user);

    // Clear the name in its box, type a new one and press Enter.
    interact(&mut app, |screen| {
        screen.click("New column").expect("the name box");
        for _ in 0.."New column".len() {
            screen.tap_key(Key::Named(Named::Backspace));
        }
        screen.typewrite("Triage");
        screen.tap_key(Key::Named(Named::Enter));
    });
    let renamed = names(&app);
    assert!(renamed.contains(&"Triage".to_owned()));
    assert!(!renamed.contains(&"New column".to_owned()));
    assert_eq!(renamed.len(), added.len());
    // The typed text is used up: the box shows the saved name again.
    assert!(app.settings.as_ref().unwrap().column_names.is_empty());
}
