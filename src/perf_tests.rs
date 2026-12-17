//! Cost of the UI thread on a big state (issue #379). The state is made here,
//! in memory; the real data file is never read. The data folder is the
//! temporary one from `test_app`.

use crate::model::{Agent, ModelSpec, Role, Who};
use crate::tests::test_app;
use crate::{App, Message, demo, store};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// 47 agents, 5,000 chat entries, 2 projects, 8 columns each.
fn big_app() -> App {
    let mut app = test_app();
    let mut state = demo::state();
    let mut first = state.projects.remove(0);
    first.columns.truncate(8);
    while first.columns.len() < 8 {
        let mut copy = first.columns[first.columns.len() - 1].clone();
        copy.id += 100 + first.columns.len() as u64;
        first.columns.push(copy);
    }
    let spec: ModelSpec = first.chief_spec.clone();
    let mut agents = first.agents.len();
    while agents < 47 {
        let id = first.next();
        let mut worker = Agent::new(
            id,
            format!("worker:{id}"),
            Role::Worker { repo: 0, card: 0 },
            spec.clone(),
            PathBuf::new(),
        );
        worker.busy = agents % 5 == 0;
        first.agents.push(worker);
        agents += 1;
    }
    // The chief (the chat on screen) gets a full chat; the rest share the rest.
    let others = first.agents.len() - 1;
    for (at, agent) in first.agents.iter_mut().enumerate() {
        let count = if at == 0 { 400 } else { (5000 - 400) / others };
        agent.transcript.clear();
        for n in 0..count {
            let who = match n % 4 {
                0 => Who::User,
                1 => Who::Tool,
                _ => Who::Agent,
            };
            agent.push(
                who,
                format!("Message {n}: {}", "some words of a reply ".repeat(8)),
            );
        }
    }
    let mut second = first.clone();
    second.key = crate::model::fresh_key();
    second.name = "Second".to_owned();
    state.projects = vec![first, second];
    state.current = Some(0);
    app.state = state;
    app.selected = app.state.projects[0].chief().map(|a| a.id);
    app
}

fn time<T>(what: &str, work: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let out = work();
    let took = start.elapsed();
    println!("PERF {what}: {:.1} ms", took.as_secs_f64() * 1000.0);
    (out, took)
}

/// The limit is far above the real cost (release: save 6 ms, the rest under
/// 10 ms) so a slow or loaded CI machine and a debug build still pass. It
/// fails only when a call gets many times slower, as a freeze would.
const LIMIT: Duration = Duration::from_millis(250);

#[test]
fn one_update_or_view_on_a_big_state_stays_fast() {
    let mut app = big_app();
    let entries: usize = app.state.projects[0]
        .agents
        .iter()
        .map(|a| a.transcript.len())
        .sum();
    assert_eq!((app.state.projects[0].agents.len(), entries), (47, 5000));
    let _ = app.update(Message::Tick);
    let mut slow = Vec::new();
    let mut check = |what: &str, took: Duration| {
        if took > LIMIT {
            slow.push(format!("{what}: {took:?}"));
        }
    };
    check("save", time("save", || assert!(store::save(&app.state))).1);
    check(
        "update(Tick)",
        time("update(Tick)", || {
            let _ = app.update(Message::Tick);
        })
        .1,
    );
    check(
        "update(mouse move)",
        time("update(mouse move)", || {
            let _ = app.update(Message::Mouse(iced::mouse::Event::CursorMoved {
                position: iced::Point::new(10.0, 10.0),
            }));
        })
        .1,
    );
    check(
        "after_change",
        time("after_change", || {
            let _ = app.after_change(0);
        })
        .1,
    );
    check(
        "open the 400-message chat",
        time("open the 400-message chat", || {
            app.chat_rows = Default::default();
            app.sync_texts();
        })
        .1,
    );
    check(
        "chat sync and keep",
        time("chat sync and keep", || {
            app.sync_texts();
            let _ = crate::ui::chat::keep(&mut app);
        })
        .1,
    );
    check(
        "view",
        time("view", || {
            let _ = app.view();
        })
        .1,
    );
    assert!(slow.is_empty(), "over {LIMIT:?}: {slow:?}");
}

/// #525: what a save costs the UI thread, before (serialize and write there)
/// and after (the text handed to the writer thread). Run with
/// `cargo test --release save_cost -- --nocapture` for real numbers.
#[test]
fn save_cost_on_the_ui_thread_before_and_after() {
    let app = big_app();
    let state = &app.state;
    let size = serde_json::to_vec(state).unwrap().len();
    let median = |what: &str, work: &mut dyn FnMut()| {
        let mut runs: Vec<Duration> = (0..15)
            .map(|_| {
                let start = Instant::now();
                work();
                start.elapsed()
            })
            .collect();
        runs.sort();
        let (low, mid, high) = (runs[0], runs[runs.len() / 2], runs[runs.len() - 1]);
        println!(
            "PERF {what}: median {:.2} ms (min {:.2}, max {:.2})",
            mid.as_secs_f64() * 1000.0,
            low.as_secs_f64() * 1000.0,
            high.as_secs_f64() * 1000.0
        );
        mid
    };
    println!("PERF state.json size: {:.2} MB", size as f64 / 1e6);
    median("serialize only", &mut || {
        let _ = serde_json::to_vec(state).unwrap();
    });
    median("clone only", &mut || {
        let _ = state.clone();
    });
    median("before: serialize + write on the UI thread", &mut || {
        assert!(store::save_here(state));
    });
    let after = median("after: store::save on the UI thread", &mut || {
        assert!(store::save(state));
    });
    assert!(store::finish());
    assert!(after < LIMIT, "store::save took {after:?}");
}

/// #538: the first frame with the 400-message chat on screen. Its view and
/// first layout run on the UI thread before the window shows anything, so a
/// change that lays out the whole chat (not only the rows on screen) shows
/// here. The fonts are made ready first, as `main` does while the window
/// opens.
#[test]
fn first_frame_with_a_long_chat_stays_fast() {
    if let Some(warm) = crate::ui::warm_fonts() {
        warm.join().expect("the font thread finishes");
    }
    let mut app = big_app();
    app.sync_texts();
    let size = iced::Size::new(1600.0, 1000.0);
    let (screen, took) = time("first view and layout, long chat", || {
        iced_test::Simulator::with_size(iced::Settings::default(), size, app.view())
    });
    drop(screen);
    assert!(took < LIMIT, "first view and layout took {took:?}");
}
