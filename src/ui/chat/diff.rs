//! The "Changed files" block after a worker's turn (#97): each file with the
//! lines it added and removed, and its diff under it once clicked. A diff is
//! read from git only when opened, off the window thread (see `changes`),
//! and is forgotten when closed.

use std::collections::HashMap;

use iced::widget::text::Span;
use iced::widget::{Column, container, rich_text, row, span, text};
use iced::{Center, Color, Fill, Font, Task};

use super::Event;
use crate::changes::{self, Changes, Diff, Line, Loaded, Mark};
use crate::focus::button;
use crate::icons::{Icon, icon};
use crate::model::{AgentId, Entry};
use crate::style::{
    LANE, LINE_SOFT, MUTED, ORANGE, TEXT, TEXT_2, alpha, code_ink, ghost, icon_size, panel, radius,
    semibold, sp, text_size,
};
use crate::ui::{El, tip};
use crate::words;
use crate::{App, Message};

/// The widest the block gets, as a message.
const WIDEST: f32 = crate::layout::CHAT_MAX;

/// One open diff: agent, entry, file.
pub type Key = (AgentId, u64, usize);

/// A file whose diff is open.
#[derive(Clone, Debug, PartialEq)]
pub struct Open {
    /// None while git reads it.
    pub loaded: Option<Loaded>,
    /// The user asked for all of a long diff.
    pub all: bool,
}

/// The diffs open in the chats, kept until closed. Never saved.
pub type Opened = HashMap<Key, Open>;

/// A click on a file: opens its diff and starts reading it, or closes it.
pub fn toggle(app: &mut App, agent: AgentId, entry: u64, file: usize) -> Task<Message> {
    let key = (agent, entry, file);
    super::hold(app, entry as usize | crate::chatlog::MORE);
    if app.chat_rows.diffs.remove(&key).is_some() {
        return Task::none();
    }
    let wanted = app
        .state
        .current
        .and_then(|at| app.state.projects.get(at))
        .and_then(|project| project.agent(agent))
        .and_then(|found| {
            let shown = found.transcript.iter().find(|e| e.id == entry)?;
            let changes = shown.changes.as_ref()?;
            let file = changes.files.get(file)?;
            Some(changes::Wanted::new(found.cwd.clone(), changes, file))
        });
    let Some(wanted) = wanted else {
        return Task::none();
    };
    let open = Open {
        loaded: None,
        all: false,
    };
    app.chat_rows.diffs.insert(key, open);
    let read = move |loaded| Message::Chat(Event::DiffRead(agent, entry, file, loaded));
    // The demo has no folders: it shows a sample.
    if app.demo {
        return Task::done(read(crate::demo::diff()));
    }
    Task::perform(changes::load(wanted), read)
}

/// A diff came in. One closed meanwhile stays closed.
pub fn read(app: &mut App, key: Key, loaded: Loaded) {
    if let Some(open) = app.chat_rows.diffs.get_mut(&key) {
        open.loaded = Some(loaded);
    }
}

/// "Show all" under a long diff.
pub fn show_all(app: &mut App, key: Key) {
    if let Some(open) = app.chat_rows.diffs.get_mut(&key) {
        open.all = true;
    }
}

/// What Copy copies: one line for each file.
pub fn copy_text(changes: &Changes) -> String {
    let mut lines = vec![words::changed_files(
        changes.files.len() + changes.more,
        changes.added,
        changes.removed,
    )];
    for file in &changes.files {
        lines.push(if file.binary {
            format!("{}  {}", file.path, words::BINARY)
        } else {
            format!("{}  +{} −{}", file.path, file.added, file.removed)
        });
    }
    if changes.more > 0 {
        lines.push(words::more_files(changes.more));
    }
    lines.join("\n")
}

/// "+12 −3" in the colours of a diff.
fn counts<'a>(added: u64, removed: u64) -> El<'a> {
    row![
        text(format!("+{added}"))
            .size(text_size::CAPTION)
            .font(Font::MONOSPACE)
            .color(code_ink::ADDED),
        text(format!("−{removed}"))
            .size(text_size::CAPTION)
            .font(Font::MONOSPACE)
            .color(code_ink::REMOVED),
    ]
    .spacing(sp::S6)
    .into()
}

/// The block: its title, then each file, with the open ones' diffs.
pub fn view<'a>(opened: &'a Opened, agent: AgentId, entry: &Entry, changes: &Changes) -> El<'a> {
    let files = changes.files.len() + changes.more;
    let title = row![
        icon(Icon::Code, icon_size::SM, MUTED),
        text(words::CHANGED_FILES)
            .size(text_size::CAPTION)
            .font(semibold())
            .color(TEXT),
        text(words::file_count(files))
            .size(text_size::CAPTION)
            .color(MUTED),
        counts(changes.added, changes.removed),
    ]
    .spacing(sp::S8)
    .align_y(Center);
    let mut all = Column::new().spacing(sp::S2).push(title);
    for (at, file) in changes.files.iter().enumerate() {
        let open = opened.get(&(agent, entry.id, at));
        let arrow = if open.is_some() {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        let numbers = if file.binary {
            text(words::BINARY)
                .size(text_size::CAPTION)
                .color(MUTED)
                .into()
        } else {
            counts(u64::from(file.added), u64::from(file.removed))
        };
        let line = row![
            icon(arrow, icon_size::XS, MUTED),
            container(
                text(file.path.clone())
                    .size(text_size::CAPTION)
                    .font(Font::MONOSPACE)
                    .color(TEXT_2)
                    .wrapping(text::Wrapping::None)
            )
            .width(Fill)
            .clip(true),
            numbers,
        ]
        .spacing(sp::S8)
        .align_y(Center);
        let press = Message::Chat(Event::Diff(agent, entry.id, at));
        let line = button(line)
            .width(Fill)
            .padding(sp::CHIP)
            .style(ghost(false))
            .on_press(press);
        all = all.push(tip(line, words::OPEN_DIFF));
        if let Some(open) = open {
            let key = (agent, entry.id, at);
            all = all.push(body(open, key, changes.to.is_none()));
        }
    }
    if changes.more > 0 {
        all = all.push(
            text(words::more_files(changes.more))
                .size(text_size::CAPTION)
                .color(MUTED),
        );
    }
    container(all)
        .width(Fill)
        .max_width(WIDEST)
        .padding([sp::S8, sp::S12])
        .style(panel(LANE, LINE_SOFT, radius::MD))
        .into()
}

/// What is under an open file: its lines, or why there are none.
fn body<'a>(open: &'a Open, key: Key, as_now: bool) -> El<'a> {
    let say =
        |words: String| -> El<'a> { text(words).size(text_size::CAPTION).color(MUTED).into() };
    let inner: El<'a> = match &open.loaded {
        None => say(words::DIFF_LOADING.to_owned()),
        Some(Loaded::Gone) => row![
            icon(Icon::Alert, icon_size::XS, ORANGE),
            say(words::FOLDER_GONE.to_owned())
        ]
        .spacing(sp::S6)
        .align_y(Center)
        .into(),
        Some(Loaded::Binary) => say(words::BINARY_DIFF.to_owned()),
        Some(Loaded::Same) => say(words::DIFF_SAME.to_owned()),
        Some(Loaded::Failed(why)) => say(words::diff_failed(why)),
        Some(Loaded::Diff(diff)) => lines(diff, open.all, key, as_now),
    };
    container(inner)
        .width(Fill)
        .padding([sp::S6, sp::S8])
        .style(panel(crate::style::BG, LINE_SOFT, radius::SM))
        .into()
}

/// The lines of a diff, with their numbers, then what was left out.
fn lines<'a>(diff: &'a Diff, all: bool, key: Key, as_now: bool) -> El<'a> {
    let (shown, left) = diff.shown(all);
    // Each number takes as many places as the largest one.
    let widest = shown
        .iter()
        .map(|line| line.old.max(line.new))
        .max()
        .unwrap_or(0)
        .to_string()
        .len();
    let mut list = Column::new();
    if as_now {
        list = list.push(
            text(words::DIFF_AS_NOW)
                .size(text_size::CAPTION)
                .color(MUTED),
        );
    }
    list = list.extend(
        shown
            .chunk_by(|a, b| a.mark == b.mark)
            .map(|run| one(run, widest)),
    );
    if left > 0 && !all {
        let more = button(
            text(words::show_all_lines(diff.total))
                .size(text_size::CAPTION)
                .color(crate::style::BLUE),
        )
        .padding(sp::CHIP)
        .style(ghost(false))
        .on_press(Message::Chat(Event::DiffAll(key.0, key.1, key.2)));
        list = list.push(more);
    } else if left > 0 {
        list = list.push(
            text(words::lines_left_out(left))
                .size(text_size::CAPTION)
                .color(MUTED),
        );
    }
    list.into()
}

/// The colour behind a line and of its words.
fn ink(mark: Mark) -> (Color, Color) {
    match mark {
        Mark::Added => (code_ink::ADDED.scale_alpha(alpha::TINT), TEXT),
        Mark::Removed => (code_ink::REMOVED.scale_alpha(alpha::TINT), TEXT),
        Mark::Same => (Color::TRANSPARENT, TEXT_2),
        Mark::Hunk => (code_ink::META.scale_alpha(alpha::WASH), code_ink::META),
        Mark::Note => (Color::TRANSPARENT, MUTED),
    }
}

/// A run of lines with the same mark: each one's old and new numbers, its
/// sign, its words. One rich text for the whole run, so 3000 lines are a few
/// hundred widgets at most (often a handful), and scrolling them stays light.
fn one<'a>(lines: &'a [Line], widest: usize) -> El<'a> {
    let number = |n: u32| match n {
        0 => " ".repeat(widest),
        n => format!("{n:>widest$}"),
    };
    let mark = lines.first().map_or(Mark::Same, |line| line.mark);
    let (fill, words) = ink(mark);
    let sign = match mark {
        Mark::Added => "+ ",
        Mark::Removed => "− ",
        Mark::Same => "  ",
        Mark::Hunk | Mark::Note => "",
    };
    let mut spans: Vec<Span<'a, (), Font>> = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        if at > 0 {
            spans.push(span("\n"));
        }
        if line.mark != Mark::Hunk {
            let numbers = format!("{} {} ", number(line.old), number(line.new));
            spans.push(span(numbers).color(MUTED));
            spans.push(span(sign).color(words));
        }
        spans.push(span(line.text.as_str()).color(words));
    }
    container(
        rich_text(spans)
            .size(text_size::CAPTION)
            .font(Font::MONOSPACE),
    )
    .width(Fill)
    .padding([0.0, sp::S4])
    .style(panel(fill, fill, 0.0))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::File;

    fn changes() -> Changes {
        Changes {
            from: "a".into(),
            to: None,
            files: vec![
                File {
                    path: "src/main.rs".into(),
                    added: 3,
                    removed: 1,
                    binary: false,
                },
                File {
                    path: "logo.png".into(),
                    added: 0,
                    removed: 0,
                    binary: true,
                },
            ],
            more: 2,
            added: 9,
            removed: 4,
        }
    }

    /// The demo's first project, with a worker whose folder is gone and whose
    /// last turn changed files: the app, the worker and that entry.
    fn worker_app() -> (App, AgentId, u64) {
        let mut app = crate::tests::test_app();
        app.state.projects = vec![crate::demo::state().projects.remove(0)];
        app.state.current = Some(0);
        let agent = app.state.projects[0]
            .agents
            .iter_mut()
            .find(|a| matches!(a.role, crate::model::Role::Worker { .. }))
            .unwrap();
        agent.cwd = std::env::temp_dir().join("sugento-no-such-folder-97");
        let entry = crate::demo::changed_files(agent);
        let id = agent.id;
        app.selected = Some(id);
        (app, id, entry)
    }

    #[test]
    fn a_click_opens_the_diff_at_once_and_reads_it_later() {
        let (mut app, id, entry) = worker_app();
        let key = (id, entry, 0);
        let _ = toggle(&mut app, id, entry, 0);
        // The click only opens it: git runs in the task it gave back.
        let waiting = Open {
            loaded: None,
            all: false,
        };
        assert_eq!(app.chat_rows.diffs[&key], waiting);
        let _ = view(
            &app.chat_rows.diffs,
            id,
            &entry_of(&app, id, entry),
            &changes(),
        );
        read(&mut app, key, crate::demo::diff());
        let Some(Loaded::Diff(diff)) = &app.chat_rows.diffs[&key].loaded else {
            panic!("the diff came in");
        };
        assert!(
            diff.lines
                .iter()
                .any(|l| l.text.contains("never below zero"))
        );
        // The diff is never part of what is saved.
        let saved = serde_json::to_string(&app.state).unwrap();
        assert!(saved.contains("tests/gift_cards.rs"));
        assert!(!saved.contains("never below zero"));
        // A second click closes it; a read that comes in late stays out.
        let _ = toggle(&mut app, id, entry, 0);
        assert!(app.chat_rows.diffs.is_empty());
        read(&mut app, key, Loaded::Same);
        assert!(app.chat_rows.diffs.is_empty());
    }

    #[test]
    fn a_folder_that_is_gone_says_so() {
        let (mut app, id, entry) = worker_app();
        let task = toggle(&mut app, id, entry, 1);
        drop(task);
        // What the read gives for a removed folder (see `changes` tests).
        read(&mut app, (id, entry, 1), Loaded::Gone);
        let open = &app.chat_rows.diffs[&(id, entry, 1)];
        assert_eq!(open.loaded, Some(Loaded::Gone));
        let _ = body(open, (id, entry, 1), false);
    }

    #[test]
    fn a_turns_changes_become_one_line_in_its_chat() {
        let (mut app, id, _) = worker_app();
        let before = app.state.projects[0].agent(id).unwrap().transcript.len();
        let thread = crate::model::Thread::General;
        let _ = app.update(Message::TurnChanged(0, id, thread, Some(changes())));
        let agent = app.state.projects[0].agent(id).unwrap();
        assert_eq!(agent.transcript.len(), before + 1);
        let last = agent.transcript.last().unwrap();
        assert_eq!(last.text, "Changed 4 files: +9 −4");
        assert_eq!(last.changes, Some(changes()));
        // A turn that changed nothing adds nothing.
        let _ = app.update(Message::TurnChanged(0, id, thread, None));
        let agent = app.state.projects[0].agent(id).unwrap();
        assert_eq!(agent.transcript.len(), before + 1);
        // A folder look for a turn that is not running is dropped.
        let _ = app.update(Message::TurnBegan(0, id, 7, Some(Default::default())));
        assert!(app.turn_starts.is_empty());
    }

    fn entry_of(app: &App, id: AgentId, entry: u64) -> Entry {
        let agent = app.state.projects[0].agent(id).unwrap();
        agent
            .transcript
            .iter()
            .find(|e| e.id == entry)
            .unwrap()
            .clone()
    }

    #[test]
    fn copy_lists_each_file_with_its_counts() {
        assert_eq!(
            copy_text(&changes()),
            "Changed 4 files: +9 −4\nsrc/main.rs  +3 −1\nlogo.png  binary\nand 2 more files"
        );
    }
}
