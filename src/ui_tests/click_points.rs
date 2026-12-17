//! More click points of the release smoke list (issue #235), headless: chat
//! folds, the "Reduce motion" switch and the long `.mcp.json` box. The
//! others (columns, Plan tab, model pickers, the short MCP box and the other
//! Settings switches) are in the parent file. Nothing here touches the
//! desktop: the screen is built in memory and the clicks go to it.

use super::*;

/// Runs `steps` on the open chat alone, then gives its messages to the app.
/// Folding a row starts no async work, so none may start.
fn interact_chat(app: &mut App, steps: impl FnOnce(&mut Simulator<'_, Message>)) {
    let messages: Vec<Message> = {
        let mut screen = chat_screen(app);
        steps(&mut screen);
        screen.into_messages().collect()
    };
    let mut units = 0;
    for message in messages {
        units += app.update(message).units();
    }
    assert_eq!(units, 0, "a click on a fold started async work");
}

/// Clicks the first text that starts with `prefix`.
fn click_starting(screen: &mut Simulator<'_, Message>, prefix: &'static str) {
    let found = screen
        .find(move |c: Candidate<'_>| match c {
            Candidate::Text {
                content, bounds, ..
            } if content.starts_with(prefix) => Some(bounds),
            _ => None,
        })
        .expect("the text");
    screen.point_at(found.center());
    let _ = screen.simulate(iced_test::simulator::click());
}

/// How many texts the open chat draws.
fn texts_drawn(app: &App) -> usize {
    let mut screen = chat_screen(app);
    let mut count = 0;
    let _ = screen.find(|c: Candidate<'_>| -> Option<()> {
        count += usize::from(matches!(c, Candidate::Text { .. }));
        None
    });
    count
}

/// Which fold keys of the chat are open, as the flags they carry.
fn open_flags(app: &App, chief: u64) -> Vec<usize> {
    let mut flags: Vec<usize> = app
        .steps_open
        .iter()
        .filter(|(agent, _)| *agent == chief)
        .map(|(_, key)| {
            key & (crate::chatlog::TURN | crate::chatlog::MORE | crate::chatlog::EARLIER)
        })
        .collect();
    flags.sort_unstable();
    flags
}

#[test]
fn a_finished_turns_steps_fold_opens_and_closes_by_click() {
    let (mut app, chief, _) = retry_app();
    assert!(open_flags(&app, chief).is_empty());
    let folded = texts_drawn(&app);

    // The tool call before the last answer is behind one row: "1 step ...".
    interact_chat(&mut app, |screen| click_starting(screen, "1 step"));
    assert_eq!(open_flags(&app, chief), [crate::chatlog::TURN]);
    assert!(texts_drawn(&app) > folded, "the step shows once opened");

    interact_chat(&mut app, |screen| click_starting(screen, "1 step"));
    assert!(open_flags(&app, chief).is_empty());
    assert_eq!(texts_drawn(&app), folded, "closed again");
}

#[test]
fn a_long_reply_shows_more_and_less_by_click() {
    let (mut app, chief, _) = retry_app();
    let long: Vec<String> = (1..=60).map(|n| format!("Line {n}")).collect();
    app.state.projects[0]
        .agent_mut(chief)
        .unwrap()
        .push(model::Who::Agent, long.join("\n\n"));
    app.sync_texts();
    let words = crate::words::SHOW_MORE;
    let fewer = crate::words::FEWER;
    assert_eq!(where_is(&app, words).len(), 1, "the reply is cut");
    assert!(where_is(&app, fewer).is_empty());

    interact_chat(&mut app, |screen| {
        screen.click(words).expect("the Show more button");
    });
    assert_eq!(open_flags(&app, chief), [crate::chatlog::MORE]);
    assert!(where_is(&app, words).is_empty());
    assert_eq!(where_is(&app, fewer).len(), 1, "the button turns round");

    interact_chat(&mut app, |screen| {
        screen.click(fewer).expect("the Show less button");
    });
    assert!(open_flags(&app, chief).is_empty());
    assert_eq!(where_is(&app, words).len(), 1);
}

#[test]
fn an_earlier_answer_opens_and_closes_by_click() {
    let (mut app, chief, last) = retry_app();
    let _ = app.update(Message::RetryAnswer(chief, last));
    answered(&mut app, chief);
    app.sync_texts();
    let copies = |app: &App| where_is(app, crate::words::COPY).len();
    let folded = copies(&app);

    interact_chat(&mut app, |screen| {
        screen
            .click(crate::words::EARLIER_ANSWER)
            .expect("the Earlier answer row");
    });
    assert_eq!(open_flags(&app, chief), [crate::chatlog::EARLIER]);
    assert_eq!(copies(&app), folded + 1, "opened, its action bar shows");

    interact_chat(&mut app, |screen| {
        screen
            .click(crate::words::EARLIER_ANSWER)
            .expect("the Earlier answer row");
    });
    assert!(open_flags(&app, chief).is_empty());
    assert_eq!(copies(&app), folded);
}

/// Clicks the switch that is nearest to the line showing `label`. A switch
/// is a plain box with no text, so it is found by its size.
fn click_switch_of(screen: &mut Simulator<'_, Message>, label: &str) {
    let label = screen.find(label).expect("the label").bounds();
    let (right, y) = (label.x + label.width, label.center_y());
    let mut near: Vec<iced::Rectangle> = Vec::new();
    let _ = screen.find(|c: Candidate<'_>| -> Option<()> {
        let b = c.bounds();
        if matches!(c, Candidate::Container { .. })
            && b.x > right
            && b.width > 76.0
            && b.width < 100.0
            && (b.center_y() - y).abs() < 40.0
        {
            near.push(b);
        }
        None
    });
    let best = near
        .into_iter()
        .min_by(|a, b| {
            (a.center_y() - y)
                .abs()
                .total_cmp(&(b.center_y() - y).abs())
        })
        .expect("the switch");
    screen.point_at(best.center());
    let _ = screen.simulate(iced_test::simulator::click());
}

#[test]
fn reduce_motion_is_a_switch_in_the_app_page_and_is_saved() {
    let mut app = demo_app();
    assert!(!app.state.reduce_motion);
    let _ = app.update(Message::OpenSettings);
    interact(&mut app, |screen| {
        screen.click("App").expect("the App page button");
    });
    assert_eq!(app.settings.as_ref().unwrap().page, crate::ui::PAGE_APP);

    interact_sized(&mut app, TALL, |screen| {
        click_switch_of(screen, "Reduce motion");
    });
    assert!(app.state.reduce_motion);
    assert!(
        crate::store::load().reduce_motion,
        "saved to the data folder"
    );

    interact_sized(&mut app, TALL, |screen| {
        click_switch_of(screen, "Reduce motion");
    });
    assert!(!app.state.reduce_motion);
    assert!(!crate::store::load().reduce_motion);
}

#[test]
fn a_long_mcp_file_must_be_shown_in_full_before_it_can_be_approved() {
    let mut app = demo_app();
    let folder = std::env::temp_dir().join(format!("sugento-ui-mcp-long-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let server = |name: &str| {
        format!(
            r#""{name}": {{"command": "npx", "args": ["{name}-4711", "--ro"],
            "env": {{"DB_URL": "postgres://{name}"}}, "url": "http://localhost:4711/{name}"}}"#
        )
    };
    let file = format!(
        r#"{{"mcpServers": {{{}, {}, {}}}}}"#,
        server("one"),
        server("two"),
        server("three")
    );
    std::fs::write(folder.join(".mcp.json"), file).unwrap();
    app.state.projects[0].repos[0].path = folder.clone();
    app.state.projects[0].full_access = true;
    let crate::mcp::project::Load::Unapproved(ask) =
        crate::mcp::project::check(&folder, None, true)
    else {
        panic!("the file waits for a yes");
    };
    // The box shows 8 lines (`MCP_LINES` in ui.rs) until asked for the rest.
    let hidden = ask.lines.len().saturating_sub(8);
    assert!(hidden > 0, "the file is longer than the box shows");
    let hash = ask.hash.clone();
    // A line of the last server: it is unique, and past the eighth line.
    let last = ask
        .lines
        .iter()
        .find(|l| l.contains("localhost:4711/three"))
        .expect("a line of the last server")
        .clone();
    assert!(ask.lines.iter().position(|l| *l == last).unwrap() >= 8);
    app.mcp_asks.insert(folder.clone(), ask);
    let size = iced::Size::new(1024.0, 1000.0);

    // The last server is not on screen, and Approve does nothing yet.
    interact_sized(&mut app, size, |screen| {
        assert!(
            screen.find(last.as_str()).is_err(),
            "a line is still hidden"
        );
        screen.click("Approve").expect("the Approve button");
    });
    assert!(app.state.projects[0].repos[0].mcp_approved.is_none());
    assert!(app.mcp_asks.contains_key(&folder));

    // One click shows the rest, and then Approve records the file.
    let more = format!("Show {hidden} more lines");
    interact_sized(&mut app, size, |screen| {
        screen.click(more.as_str()).expect("the Show more button");
    });
    assert!(app.mcp_shown.contains(&hash));
    interact_sized(&mut app, size, |screen| {
        assert!(screen.find(last.as_str()).is_ok(), "every line shows");
        screen.click("Approve").expect("the Approve button");
    });
    assert_eq!(
        app.state.projects[0].repos[0].mcp_approved.as_deref(),
        Some(hash.as_str())
    );
    assert!(app.mcp_asks.is_empty());
    let _ = std::fs::remove_dir_all(&folder);
}
