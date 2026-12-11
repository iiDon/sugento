//! Click tests that run headless: the real screen is built in memory, the
//! clicks and keys go to it and not to the desktop, and no window opens.
//! The data folder is a temporary one (see `test_app`), no agent starts and
//! there is no network.

use crate::tests::test_app;
use crate::{App, Message, demo, model};
use iced::keyboard::{Key, key::Named};
use iced_test::Simulator;

/// Runs `steps` on the current screen as one person would, then gives every
/// message it made to the app, like the real window does. The drawer is
/// chosen in `.cargo/config.toml`.
fn interact(app: &mut App, steps: impl FnOnce(&mut Simulator<'_, Message>)) {
    let messages: Vec<Message> = {
        let mut screen = Simulator::new(app.view());
        steps(&mut screen);
        screen.into_messages().collect()
    };
    // A Task is async work (agents, network, timers). These tests start none,
    // so each one must come back empty; a test that needs one must say so.
    for message in messages {
        let task = app.update(message);
        assert_eq!(task.units(), 0, "a click started async work");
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
    // The typed text was used by the rename, so no half-typed name is kept.
    assert!(app.settings.as_ref().unwrap().column_names.is_empty());
}
