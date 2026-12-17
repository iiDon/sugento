//! The list of the chat: which things are in it, and the scrolling.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

use crate::focus::button;
use iced::widget::scrollable::AbsoluteOffset;
use iced::widget::text_editor::Action;
use iced::widget::{Column, Space, column, container, row, scrollable, sensor, stack, text};
use iced::{Center, Color, Fill, Padding, Size, Task};

use super::diff;
use super::filter::{self, Filter};
use super::hover::{self, Side};
use super::message::{self, Look, Retry};
use super::row::{
    Id, Kind, Party, Quote, Row, live_text, quote as quoted, rows as rows_of, sent as sent_of,
};
use super::search::{self, Find, Place};
use super::tools;
use super::window::{self, Jump, Key, Reading, View};
use crate::chatlog;
use crate::icons::{Icon, icon};
use crate::model::{Agent, AgentId, Entry, MailId, Project, Role, Thread, Who};
use crate::question;
use crate::status::State as Status;
use crate::style::{BLUE, CARD, FOUND_HERE, GREEN, MUTED, TEXT, VIOLET, mix, panel, solid, sp};
use crate::style::{alpha, icon_size, radius, text_size, tint};
use crate::ui::{
    El, PAD, byline, ghost, labeled, offset, question_card, rich, status_color, typing, update_card,
};
use crate::words;
use crate::{App, Message};

/// The room between two things in the chat, also between two messages of
/// one group.
const GAP: f32 = sp::S6;
/// The extra room above a new group.
const ROOM: f32 = sp::S12;
/// The scrolling list, for moving it.
const LIST: &str = "chat-rows";
/// How long a message flashes after a click on its quote.
const FLASH: Duration = Duration::from_millis(1600);
/// Messages from one sender this close in seconds share a header.
const TOGETHER: u64 = 5 * 60;
/// Scrolled up further than this, there is a button back to the newest.
const AWAY: f32 = 80.0;
/// How far the chat scrolls before the words near the screen are looked at
/// again. Words are made `window::MAKE` past the screen, rows built only
/// `window::OVER` past it, so this is far less than the difference.
const STEP: f32 = 100.0;
/// How long a code block's Copy button says "Copied".
const COPIED: Duration = Duration::from_millis(1500);

/// What happens inside the new chat.
#[derive(Clone, Debug)]
pub enum Event {
    /// The mouse in a message's words: which message, block and editor.
    Select(u64, usize, usize, Action),
    /// A click on a quote, to the message it quotes.
    Jump(Key),
    /// Back to the newest message.
    Latest,
    /// A click on a chip, to read one conversation.
    Filter(Filter),
    /// The search bar over the chat (Ctrl+F).
    Find(Find),
    /// The Copy button of a code block (message, block): its exact code.
    CopyCode(u64, usize, String),
    /// The moment of "Copied" on a code block may be over.
    CopyShown,
    /// A link of a message: its address, opened in the browser.
    OpenLink(String),
    /// A click on a file of a turn's changed files (agent, entry, file):
    /// its diff opens, or closes.
    Diff(AgentId, u64, usize),
    /// A file's diff came in from git.
    DiffRead(AgentId, u64, usize, crate::changes::Loaded),
    /// "Show all" under a long diff.
    DiffAll(AgentId, u64, usize),
}

pub fn update(app: &mut App, event: Event) -> Task<Message> {
    let view = &mut app.chat_rows;
    match event {
        Event::Select(key, part, editor, action) => {
            view.texts.perform(key, part, editor, action);
            Task::none()
        }
        Event::CopyCode(key, part, code) => {
            view.texts.copied = Some(((key, part), Instant::now()));
            // Made when run, inside the runtime that keeps time.
            let wait = async { tokio::time::sleep(COPIED).await };
            let over = Task::perform(wait, |()| Message::Chat(Event::CopyShown));
            Task::batch([iced::clipboard::write(code), over])
        }
        Event::OpenLink(address) => {
            // Checked again here, whatever sent it: only web and mail
            // addresses are ever opened, and never through a shell.
            if let Some(address) = super::markdown::safe_link(&address)
                && crate::link_command(&address).spawn().is_err()
            {
                app.notice = Some(words::OPEN_FAILED.to_owned());
            }
            Task::none()
        }
        Event::CopyShown => {
            // A later copy keeps its own moment.
            let early = Duration::from_millis(50);
            if view
                .texts
                .copied
                .is_some_and(|(_, at)| at.elapsed() + early >= COPIED)
            {
                view.texts.copied = None;
            }
            Task::none()
        }
        Event::Latest => {
            view.jump = None;
            view.reading = None;
            view.away = None;
            view.from_end = 0.0;
            scroll_to(0.0)
        }
        Event::Filter(filter) => {
            let Some(agent) = app.selected else {
                return Task::none();
            };
            view.narrow(agent, filter);
            view.jump = None;
            view.reading = None;
            view.away = None;
            view.from_end = 0.0;
            scroll_to(0.0)
        }
        Event::Jump(key) => {
            let Some(agent) = app.selected else {
                return Task::none();
            };
            // A quoted message that the chip hides is shown in all of the chat.
            let hidden = shown(app).is_some_and(|(project, agent)| {
                !List::new(app, project, agent).keys.contains(&key)
            });
            let view = &mut app.chat_rows;
            if hidden {
                view.narrow(agent, Filter::All);
                view.reading = None;
            }
            view.jump = Some(Jump {
                agent,
                key,
                until: Instant::now() + FLASH,
            });
            follow(app)
        }
        Event::Find(find) => self::find(app, find),
        Event::Diff(agent, entry, file) => diff::toggle(app, agent, entry, file),
        Event::DiffRead(agent, entry, file, loaded) => {
            diff::read(app, (agent, entry, file), loaded);
            Task::none()
        }
        Event::DiffAll(agent, entry, file) => {
            diff::show_all(app, (agent, entry, file));
            Task::none()
        }
    }
}

/// What the search bar does. Every move shows the match it lands on.
fn find(app: &mut App, find: Find) -> Task<Message> {
    let search = &mut app.chat_rows.search;
    let mut focus = Task::none();
    match find {
        Find::Open => {
            search.open = true;
            refresh(app);
            focus = Task::batch([
                iced::widget::operation::focus(search::INPUT),
                iced::widget::operation::select_all(search::INPUT),
            ]);
        }
        Find::Close => {
            search.close();
            let view = &mut app.chat_rows;
            view.texts.paint(view.search.marks());
            return crate::focus::composer();
        }
        Find::Query(query) => search.look_for(query),
        Find::Next => search.step(1),
        Find::Prev => search.step(-1),
        Find::Everywhere(on) => {
            search.everywhere = on;
            refresh(app);
        }
    }
    let view = &mut app.chat_rows;
    view.texts.paint(view.search.marks());
    Task::batch([focus, show(app)])
}

/// Reads the chat into the search index again when it changed since the
/// last time: a new message, another chat, thread or chip. Runs on updates,
/// never on drawing, and does nothing while the chat stays the same.
fn refresh(app: &mut App) {
    if !app.chat_rows.search.open {
        return;
    }
    let Some((project, agent)) = shown(app) else {
        return;
    };
    let everywhere = app.chat_rows.search.everywhere;
    let thread = (agent.role == Role::Chief && !everywhere).then(|| app.open_thread());
    let mut hasher = DefaultHasher::new();
    let open_cards = project.cards.iter().filter(|card| !card.is_over());
    (
        app.chat_rows.synced,
        agent.busy,
        agent.turn_started,
        thread,
        everywhere,
        app.chat_rows.filter_of(agent.id),
        open_cards.map(|card| card.id).collect::<Vec<_>>(),
    )
        .hash(&mut hasher);
    let stamp = hasher.finish();
    if app.chat_rows.search.fresh(stamp) {
        return;
    }
    let (places, sources) = searched(app, project, agent, thread);
    // Read from the words, not from what is on screen: most messages are
    // off it, and have no editors.
    let search = &app.chat_rows.search;
    let read = sources
        .into_iter()
        .filter(|&(key, _, _)| !search.knows(key))
        .map(|(key, plain, words)| (key, super::text::lines(plain, words)))
        .collect();
    let view = &mut app.chat_rows;
    view.search.index(stamp, places, read);
    view.texts.paint(view.search.marks());
}

/// The messages search looks in, in the order the chat lists them: those of
/// `thread` (or of every thread) as the chip narrows the chat, also those a
/// finished turn folds away. Also the words of each, by text key.
fn searched<'a>(
    app: &App,
    project: &'a Project,
    agent: &'a Agent,
    thread: Option<Thread>,
) -> (Vec<Place>, Vec<(u64, bool, &'a str)>) {
    let list = List::build(app, project, agent, |_| true, thread);
    let homes = project.homes();
    let mut sources = Vec::new();
    let found = list
        .items
        .iter()
        .zip(&list.keys)
        .filter_map(|(item, &key)| {
            let (row, fold, more) = match *item {
                Item::Entry(at) => {
                    let fold = list.folds[at].map(|first| list.entry_key(first) | chatlog::TURN);
                    (&list.rows[at], fold, list.entry_key(at) | chatlog::MORE)
                }
                Item::Sent(at) => {
                    let row = &list.sent[at];
                    let more =
                        row.mail.unwrap_or_default() as usize | chatlog::MORE | chatlog::TURN;
                    (row, None, more)
                }
                Item::Fold(_) | Item::Steps { .. } => return None,
            };
            let entry = row.entry?;
            if entry.who == Who::Tool || entry.moved_to.is_some() {
                return None;
            }
            // An answer set aside by Retry is folded on its own row.
            let fold = match *item {
                Item::Entry(_) if entry.replaced => {
                    fold.or(Some(entry.id as usize | chatlog::EARLIER))
                }
                _ => fold,
            };
            let (plain, words) = words_of(entry);
            // Only answers and mail are shown cut (see `message::view`).
            let cuts = !plain
                && entry.question.is_none()
                && entry.report.is_none()
                && row.kind != Kind::System;
            let cut = chatlog::cut(words).filter(|_| cuts);
            let full = super::text::key(row.id, plain, words);
            let cut = cut.map(|cut| (super::text::key(row.id, plain, cut), cut));
            sources.push((full, plain, words));
            sources.extend(cut.map(|(key, cut)| (key, plain, cut)));
            Some(Place {
                key,
                thread: homes.of(row.thread),
                fold,
                more,
                full,
                cut: cut.map(|(key, _)| key),
            })
        });
    let places = found.collect();
    (places, sources)
}

/// Brings the match the search is on into view: its thread, the turn that
/// folds it and the rest of a long message open, and the list scrolls to it.
fn show(app: &mut App) -> Task<Message> {
    let Some((project, chat)) = shown(app) else {
        return Task::none();
    };
    let project_key = project.key;
    let Some((place, hidden)) = app.chat_rows.search.target() else {
        return Task::none();
    };
    let (agent, threads) = (chat.id, chat.role == Role::Chief);
    let (key, thread) = (place.key, place.thread);
    let opens: Vec<usize> = place
        .fold
        .into_iter()
        .chain(hidden.then_some(place.more))
        .collect();
    if threads && thread != app.open_thread() {
        // Only the screen moves. `OpenThread` would mark the threads read
        // that the search passes through (each word typed can land in
        // another one); the thread is marked when the user leaves it.
        app.thread = thread;
        app.thread_project = project_key;
    }
    app.steps_open
        .extend(opens.into_iter().map(|key| (agent, key)));
    let view = &mut app.chat_rows;
    view.reading = None;
    view.jump = Some(Jump {
        agent,
        key,
        until: Instant::now() + FLASH,
    });
    follow(app)
}

/// The open project and the agent whose chat is shown.
fn shown(app: &App) -> Option<(&Project, &Agent)> {
    let project = app.state.projects.get(app.state.current?)?;
    Some((project, project.agent(app.selected?)?))
}

/// What the agent and other agents said in the open chat, as it lists them
/// (its thread and chip), oldest first: what Ctrl+R quotes.
pub fn replies(app: &App) -> Vec<(u64, &str)> {
    let Some((project, agent)) = shown(app) else {
        return Vec::new();
    };
    fn reply(entry: &Entry) -> Option<(u64, &str)> {
        let words = chatlog::copy_text(entry).trim();
        // An answer set aside by Retry is folded: not what Ctrl+R quotes.
        (matches!(entry.who, Who::Agent | Who::From(_)) && !words.is_empty() && !entry.replaced)
            .then_some((entry.id, words))
    }
    if app.state.old_chat {
        // The classic log has its own window and fold keys, and no chips.
        let skip = agent.transcript.len().saturating_sub(crate::ui::CHAT_SHOWN);
        let entries = &agent.transcript[skip..];
        let folds = chatlog::folds(entries, agent.busy.then_some(agent.turn_started));
        return entries
            .iter()
            .zip(folds)
            .filter(|(_, first)| {
                first.is_none_or(|at| {
                    app.steps_open
                        .contains(&(agent.id, (skip + at) | chatlog::TURN))
                })
            })
            .filter_map(|(entry, _)| reply(entry))
            .collect();
    }
    let list = List::new(app, project, agent);
    list.items
        .iter()
        .filter_map(|item| match *item {
            Item::Entry(at) => reply(list.rows[at].entry?),
            _ => None,
        })
        .collect()
}

/// Scrolls the message a jump goes to into the middle of the chat. Asked again
/// as the rows on the way get their real heights.
pub fn follow(app: &App) -> Task<Message> {
    let view = &app.chat_rows;
    let Some((project, agent)) = shown(app) else {
        return Task::none();
    };
    let Some(key) = view.jumping(agent.id) else {
        return Task::none();
    };
    let list = List::new(app, project, agent);
    let Some(at) = list.keys.iter().position(|&k| k == key) else {
        return Task::none();
    };
    let heights = list.heights(view, agent.id);
    let after: f32 = heights[at + 1..].iter().map(|height| height + GAP).sum();
    let from_end = view.under.get() + after - (view.height - heights[at]).max(0.0) / 2.0;
    scroll_to(from_end.max(0.0))
}

fn scroll_to(from_end: f32) -> Task<Message> {
    iced::widget::operation::scroll_to(
        LIST,
        AbsoluteOffset {
            x: 0.0,
            y: from_end,
        },
    )
}

/// Opens or closes a run of steps, a turn or a long message. Scrolled up, the
/// row that was clicked stays where it is.
pub fn hold(app: &mut App, key: usize) {
    let view = &app.chat_rows;
    let Some((project, agent)) = shown(app) else {
        return;
    };
    if view.from_end <= 1.0 {
        return;
    }
    let list = List::new(app, project, agent);
    let clicked = list.items.iter().position(|item| match *item {
        Item::Fold(first) => list.entry_key(first) | chatlog::TURN == key,
        Item::Steps { from, .. } => list.entry_key(from) == key,
        Item::Entry(at) => {
            let entry = list.entry_key(at);
            entry | chatlog::MORE == key || entry | chatlog::EARLIER == key
        }
        Item::Sent(_) => false,
    });
    let Some(at) = clicked else {
        return;
    };
    let reading = Reading {
        agent: agent.id,
        mark: list.keys[at],
        under: list.under(view, agent, at),
        newest: agent.last_entry,
    };
    drop(list);
    app.chat_rows.reading = Some(reading);
}

/// Notes the newest entry when the button back to the newest appears, and
/// forgets it when the button goes. It looks at where the list is, not at the
/// scroll reports, so a filter that drops repeated reports changes nothing.
fn away(app: &mut App) {
    let newest = shown(app).map(|(_, agent)| (agent.id, agent.last_entry));
    let view = &mut app.chat_rows;
    view.away = match newest {
        Some(now) if view.from_end > AWAY => view.away.filter(|(id, _)| *id == now.0).or(Some(now)),
        _ => None,
    };
}

/// Keeps what the user is reading in place. The list counts its offset from the
/// newest end, so it moves up by itself when something is added below.
pub fn keep(app: &mut App) -> Task<Message> {
    // The old view has a list of its own.
    if app.state.old_chat {
        return Task::none();
    }
    away(app);
    let from_end = app.chat_rows.from_end;
    // At the newest end the list follows by itself.
    if from_end <= 1.0 || shown(app).is_none() {
        app.chat_rows.reading = None;
        return Task::none();
    }
    let Some((project, agent)) = shown(app) else {
        return Task::none();
    };
    // The lines under the messages are gone: a turn that comes later must not
    // start from their old height.
    if !lines_below(agent, &crate::status::of_agent(project, agent)) {
        let id = agent.id;
        app.chat_rows.forget(id, Key::Below);
    }
    let view = &app.chat_rows;
    let Some((project, agent)) = shown(app) else {
        return Task::none();
    };
    let list = List::new(app, project, agent);
    let before = view.reading.filter(|reading| reading.agent == agent.id);
    let at = before.and_then(|r| list.keys.iter().position(|&key| key == r.mark));
    let mut own = false;
    let mut moved = 0.0;
    let reading = match (before, at) {
        (Some(before), Some(at)) => {
            own = list.items[at + 1..]
                .iter()
                .filter_map(|item| list.row(item))
                .any(|row| {
                    row.sender == Party::User
                        && row.entry.is_some_and(|entry| entry.id > before.newest)
                });
            let under = list.under(view, agent, at);
            moved = under - before.under;
            Some(Reading {
                under,
                newest: agent.last_entry,
                ..before
            })
        }
        // Just scrolled, or the mark is gone: start from the newest.
        _ => list.anchor().map(|at| Reading {
            agent: agent.id,
            mark: list.keys[at],
            under: list.under(view, agent, at),
            newest: agent.last_entry,
        }),
    };
    let jumping = view.jumping(agent.id).is_some();
    drop(list);
    let view = &mut app.chat_rows;
    // The user wrote something: show it.
    if own {
        view.reading = None;
        view.from_end = 0.0;
        sync_words(app);
        return scroll_to(0.0);
    }
    view.reading = reading;
    if moved.abs() < 0.5 || jumping {
        return Task::none();
    }
    view.from_end = (view.from_end + moved).max(0.0);
    let to = view.from_end;
    // The words near where the list goes are made before it is drawn.
    sync_words(app);
    scroll_to(to)
}

/// Keeps the selectable words, and the search over them, in step with the
/// chat on screen.
pub fn sync(app: &mut App) {
    sync_words(app);
    refresh(app);
}

/// The words a message shows, and whether they are plain: the user's are
/// not read as markdown.
fn words_of(entry: &Entry) -> (bool, &str) {
    // A question card shows the question without its buttons' line.
    let asked = entry.question.as_ref().map(|_| question::text(entry));
    let plain = entry.who == Who::User;
    let words = asked.unwrap_or(&entry.text);
    // The user's words are shown without their images and quote.
    let words = if plain {
        crate::quote::split_quote(crate::paste::split_attached(words).0).1
    } else {
        words
    };
    (plain, words)
}

fn sync_words(app: &mut App) {
    // A chip whose conversation is gone has no way back: show everything. The
    // list is only built while a chip is on.
    let lost = shown(app).and_then(|(project, agent)| {
        let narrowed = *app.chat_rows.filter_of(agent.id) != Filter::All;
        let gone = narrowed && List::new(app, project, agent).filter == Filter::All;
        gone.then_some(agent.id)
    });
    if let Some(id) = lost {
        app.chat_rows.narrow(id, Filter::All);
    }
    let found = app
        .state
        .current
        .and_then(|index| app.state.projects.get(index))
        .zip(app.selected)
        .and_then(|(project, id)| Some((project, project.agent(id)?)));
    let Some((project, agent)) = found else {
        let view = &mut app.chat_rows;
        view.synced = None;
        view.made = None;
        view.texts.sync(std::iter::empty());
        return;
    };
    // The words only change when an entry or a piece of mail is added.
    let stamp = (
        project.key,
        agent.id,
        agent.last_entry,
        agent.transcript.len(),
        project.last_mail,
    );
    // Which of them are near the screen changes with the scrolling, the
    // heights told, the thread, the chip, what is opened and a jump. A turn
    // starting or ending folds its steps (and the messages between them)
    // away or back, which moves what is near the screen.
    let view = &app.chat_rows;
    let jumping = view.jumping(agent.id);
    let thread = (agent.role == Role::Chief).then(|| app.open_thread());
    let mut hasher = DefaultHasher::new();
    (
        stamp,
        (agent.busy, agent.turn_started),
        thread,
        view.filter_of(agent.id),
        app.steps_open.len(),
        jumping,
        (view.from_end / STEP) as i64,
        (view.height / STEP) as i64,
        (view.under.get() / STEP) as i64,
        view.measures(),
    )
        .hash(&mut hasher);
    let near = hasher.finish();
    if view.made == Some(near) {
        return;
    }
    // Only the messages near the screen get editors: making one lays out all
    // of its words, which for every message of a long chat took tens of
    // milliseconds (#524). The rest are made as they come near.
    let list = List::new(app, project, agent);
    let heights = list.heights(view, agent.id);
    let from_end = view.from_end - view.under.get();
    let mut range = window::near(&heights, GAP, from_end, view.height, window::MAKE);
    // As `log` builds everything under the message a jump goes to.
    if let Some(at) = jumping.and_then(|key| list.keys.iter().position(|&k| k == key)) {
        range = range.start.min(at)..list.items.len();
    }
    let words: Vec<(Id, bool, &str)> = range
        .filter_map(|at| list.row(&list.items[at]))
        .filter_map(|row| Some((row.id, row.entry?)))
        // The block of changed files draws its own lines, with no editor.
        .filter(|(_, entry)| entry.who != Who::Tool && entry.changes.is_none())
        .flat_map(|(id, entry)| {
            let (plain, words) = words_of(entry);
            // A long reply is also shown cut, until it is opened.
            [Some(words), chatlog::cut(words)]
                .into_iter()
                .flatten()
                .map(move |words| (id, plain, words))
        })
        .collect();
    drop(list);
    let view = &mut app.chat_rows;
    view.synced = Some(stamp);
    view.made = Some(near);
    view.texts.sync(words.into_iter());
}

/// The lines above the messages (the help of an empty chat, see
/// `empty::chat`) and under them:
/// the words being written, what the agent is doing and how to retry.
pub fn extras<'a>(
    app: &'a App,
    agent: &'a Agent,
    status: &Status,
    speaker: &str,
    help: Option<El<'a>>,
) -> (Option<El<'a>>, Vec<El<'a>>) {
    let above = help;
    let mut below: Vec<El<'a>> = Vec::new();
    let live = live_text(agent);
    if agent.busy {
        if !live.is_empty() {
            below.push(
                column![byline(Icon::Cpu, speaker.to_owned(), GREEN), rich(live)]
                    .spacing(sp::S6)
                    .into(),
            );
        }
        let doing = if !live.is_empty() {
            "Writing".to_owned()
        } else if agent.activity.is_empty() {
            "Thinking".to_owned()
        } else {
            agent.activity.clone()
        };
        below.push(
            row![
                typing(app, BLUE),
                text(doing).size(text_size::CAPTION).color(BLUE)
            ]
            .spacing(sp::S10)
            .align_y(Center)
            .into(),
        );
    } else if waits_for_a_slot(agent) {
        below.push(
            row![
                icon(Icon::Clock, icon_size::SM, MUTED),
                text("Waiting for a free worker slot")
                    .size(text_size::CAPTION)
                    .color(MUTED)
            ]
            .spacing(sp::S8)
            .align_y(Center)
            .into(),
        );
    }
    if can_retry(status) {
        below.push(
            column![
                text(status.text(offset()))
                    .size(text_size::CAPTION)
                    .color(status_color(status)),
                button(labeled(Icon::Refresh, "Retry", BLUE))
                    .padding([sp::S6, sp::S10])
                    .style(ghost(true))
                    .on_press(Message::Retry(agent.id)),
            ]
            .spacing(sp::S8)
            .into(),
        );
    }
    (above, below)
}

fn waits_for_a_slot(agent: &Agent) -> bool {
    matches!(agent.role, Role::Worker { .. })
        && agent.ready
        && !agent.inbox.is_empty()
        && crate::resume::may_start(agent)
}

fn can_retry(status: &Status) -> bool {
    matches!(
        status,
        Status::Failed(_)
            | Status::StoppedEarly(_)
            | Status::StoppedByUser
            | Status::Paused { .. }
            | Status::Closed
    )
}

/// Whether `extras` puts any line under the messages.
fn lines_below(agent: &Agent, status: &Status) -> bool {
    agent.busy || waits_for_a_slot(agent) || can_retry(status)
}

/// One thing in the list. The numbers are places in the shown entries, and in
/// the mail the agent sent.
#[derive(Debug, PartialEq)]
enum Item {
    /// The row that hides the steps of the turn that starts folding here.
    Fold(usize),
    /// A run of steps, up to but not with `to`.
    Steps {
        from: usize,
        to: usize,
    },
    Entry(usize),
    Sent(usize),
}

/// What is listed: steps in a row are one item, a folded turn hides its entries
/// behind one, and sent mail goes before the entry `before` names for it.
fn items(
    rows: &[Row],
    before: &[usize],
    folds: &[Option<usize>],
    open: impl Fn(usize) -> bool,
) -> Vec<Item> {
    let mut items = Vec::new();
    let mut mail = 0;
    let mut index = 0;
    loop {
        while mail < before.len() && before[mail] <= index {
            items.push(Item::Sent(mail));
            mail += 1;
        }
        if index >= folds.len() {
            return items;
        }
        if let Some(first) = folds[index] {
            if first == index {
                items.push(Item::Fold(first));
            }
            if !open(first) {
                index += 1;
                continue;
            }
        }
        if rows[index].kind == Kind::Tool {
            let from = index;
            while index < folds.len()
                && rows[index].kind == Kind::Tool
                && folds[index] == folds[from]
                && (index == from || before.get(mail) != Some(&index))
            {
                index += 1;
            }
            items.push(Item::Steps { from, to: index });
        } else {
            items.push(Item::Entry(index));
            index += 1;
        }
    }
}

/// Where each sent mail goes: before the first entry said after it. When older
/// entries are not shown, neither is the mail from their time.
fn places(entries: &[Entry], sent: &mut Vec<Row>, cut: bool) -> Vec<usize> {
    if cut && let Some(first) = entries.first() {
        sent.retain(|row| row.at >= first.at);
    }
    sent.iter()
        .map(|row| {
            entries
                .iter()
                .position(|entry| entry.at > row.at)
                .unwrap_or(entries.len())
        })
        .collect()
}

/// A guess at the height of a message that was never built.
fn guess(row: &Row) -> f32 {
    // The changed files of a turn: a title and a line for each.
    if let Some(changes) = row.entry.and_then(|entry| entry.changes.as_ref()) {
        let lines = changes.files.len() + usize::from(changes.more > 0);
        return 40.0 + 24.0 * lines as f32;
    }
    // An answer set aside by Retry is one folded row.
    if row.entry.is_some_and(|entry| entry.replaced) {
        return 34.0;
    }
    let words = row.entry.map_or("", |entry| entry.text.as_str());
    let lines: usize = chatlog::cut(words)
        .unwrap_or(words)
        .lines()
        .map(|line| line.len() / 55 + 1)
        .sum();
    let around = match (row.kind, row.sender) {
        (Kind::System, _) => 0.0,
        (Kind::Mail, _) => 52.0,
        (_, Party::User) => 44.0,
        _ => 26.0,
    };
    let quote = if row.reply_to.is_some() { 48.0 } else { 0.0 };
    around + quote + 19.0 * lines as f32
}

/// Whether a message goes under the header of the one before it: the same
/// sender to the same receiver, in the same thread, a few minutes apart.
/// A reply has its own header, as it shows what it answers.
fn stacks(above: &Row, row: &Row) -> bool {
    matches!(row.kind, Kind::Message | Kind::Mail)
        && above.kind == row.kind
        && (above.sender, above.receiver) == (row.sender, row.receiver)
        && above.thread == row.thread
        && row.reply_to.is_none()
        && !above.entry.is_some_and(|entry| entry.replaced)
        && above.at > 0
        && row
            .at
            .checked_sub(above.at)
            .is_some_and(|gap| gap < TOGETHER)
}

/// Everything in an agent's chat, in order.
struct List<'a> {
    rows: Vec<Row<'a>>,
    sent: Vec<Row<'a>>,
    folds: Vec<Option<usize>>,
    items: Vec<Item>,
    keys: Vec<Key>,
    /// The agents with a chip, and what the chat is narrowed to.
    partners: Vec<&'a str>,
    filter: Filter,
    /// The chat's agent.
    me: Party<'a>,
}

/// Keeps what belongs to one thread. The tool steps belong to General.
fn in_thread(
    items: &mut Vec<Item>,
    rows: &[Row],
    sent: &[Row],
    project: &Project,
    thread: crate::model::Thread,
) {
    let homes = project.homes();
    items.retain(|item| match *item {
        Item::Entry(at) => homes.of(rows[at].thread) == thread,
        Item::Sent(at) => homes.of(sent[at].thread) == thread,
        Item::Fold(_) | Item::Steps { .. } => thread == crate::model::Thread::General,
    });
}

impl<'a> List<'a> {
    fn new(app: &App, project: &'a Project, agent: &'a Agent) -> Self {
        let entries = &agent.transcript[..];
        // What the user unfolded is remembered by entry id.
        let opened = |first: usize| {
            let key = entries[first].id as usize | chatlog::TURN;
            app.steps_open.contains(&(agent.id, key))
        };
        // The orchestrator's chat shows one thread.
        let thread = (agent.role == Role::Chief).then(|| app.open_thread());
        Self::build(app, project, agent, opened, thread)
    }

    /// The chat with the turns that `opened` says are open, and only the
    /// messages of `thread`, when there is one.
    fn build(
        app: &App,
        project: &'a Project,
        agent: &'a Agent,
        opened: impl Fn(usize) -> bool,
        thread: Option<Thread>,
    ) -> Self {
        // Every entry is listed: only the rows near the screen are built.
        let entries = &agent.transcript[..];
        // The words being written are under the list, with the other live
        // lines.
        let mut rows = rows_of(agent, 0);
        rows.truncate(entries.len());
        let mut sent = sent_of(project, agent);
        // Mail from before the entries that were dropped has nowhere to go.
        let dropped = entries.first().is_some_and(|entry| entry.id > 1);
        let before = places(entries, &mut sent, dropped);
        let partners = filter::partners(&rows, &sent);
        // Without its chip a filter could not be left.
        let filter = match app.chat_rows.filter_of(agent.id) {
            _ if partners.is_empty() => Filter::All,
            Filter::With(address) if !partners.contains(&address.as_str()) => Filter::All,
            filter => filter.clone(),
        };
        // One conversation is only its messages: nothing to fold.
        let folds = if filter == Filter::All {
            tools::folds(&rows, agent.busy.then_some(agent.turn_started))
        } else {
            vec![None; rows.len()]
        };
        let mut items = items(&rows, &before, &folds, opened);
        if filter != Filter::All {
            items.retain(|item| match *item {
                Item::Entry(at) => filter.shows(&rows[at]),
                Item::Sent(at) => filter.shows(&sent[at]),
                Item::Fold(_) | Item::Steps { .. } => false,
            });
        }
        // The tool steps belong to General.
        if let Some(thread) = thread {
            in_thread(&mut items, &rows, &sent, project, thread);
        }
        let keys = items
            .iter()
            .map(|item| match *item {
                Item::Fold(first) => Key::Fold(entries[first].id),
                Item::Steps { from, .. } => Key::Steps(entries[from].id),
                Item::Entry(at) => Key::Entry(entries[at].id),
                Item::Sent(at) => Key::Sent(sent[at].mail.unwrap_or_default()),
            })
            .collect();
        Self {
            rows,
            sent,
            folds,
            items,
            keys,
            partners,
            filter,
            me: Party::Agent(&agent.name),
        }
    }

    /// Use the same group boundary for the header, the measured row and
    /// its placeholder. Steps and folds stay with the agent's answer.
    fn room(&self, at: usize) -> f32 {
        if at == 0 {
            return 0.0;
        }
        let above = self.row(&self.items[at - 1]);
        let here = self.row(&self.items[at]);
        let together = match (above, here) {
            (Some(above), Some(here)) => stacks(above, here),
            (Some(row), None) | (None, Some(row)) => row.sender == self.me,
            (None, None) => true,
        };
        if together { 0.0 } else { ROOM }
    }

    /// How many messages came after entry `since` that the user did not write:
    /// what "Jump to latest" counts. Steps are not messages.
    fn fresh(&self, since: u64) -> usize {
        self.items
            .iter()
            .filter_map(|item| match *item {
                Item::Entry(_) => self.row(item),
                _ => None,
            })
            .filter(|row| {
                row.sender != Party::User
                    && matches!(row.kind, Kind::Message | Kind::Mail | Kind::Question)
                    && row.entry.is_some_and(|entry| entry.id > since)
            })
            .count()
    }

    /// The row of a message item.
    fn row(&self, item: &Item) -> Option<&Row<'a>> {
        match *item {
            Item::Entry(at) => Some(&self.rows[at]),
            Item::Sent(at) => Some(&self.sent[at]),
            Item::Fold(_) | Item::Steps { .. } => None,
        }
    }

    fn entry_key(&self, at: usize) -> usize {
        self.rows[at].entry.map_or(0, |entry| entry.id as usize)
    }

    /// The height of everything under item `at`.
    fn under(&self, view: &View, agent: &Agent, at: usize) -> f32 {
        let below = view.height_of(agent.id, Key::Below);
        let after = self.heights(view, agent.id);
        below.map_or(0.0, |height| height + GAP)
            + after[at + 1..].iter().map(|h| h + GAP).sum::<f32>()
    }

    /// The height of each item: as it came out, or a guess.
    fn heights(&self, view: &View, agent: AgentId) -> Vec<f32> {
        self.items
            .iter()
            .zip(&self.keys)
            .enumerate()
            .map(|(at, (item, &key))| {
                view.height_of(agent, key)
                    .unwrap_or_else(|| self.row(item).map_or(34.0, guess) + self.room(at))
            })
            .collect()
    }

    /// The newest item that never folds away: the agent's own replies and
    /// steps can, once the turn ends.
    fn anchor(&self) -> Option<usize> {
        self.items.iter().rposition(|item| {
            self.row(item)
                .is_some_and(|row| row.kind != Kind::Message || row.sender == Party::User)
        })
    }

    /// Where a click on a quote of the mail `mail` goes, when it is listed.
    fn target(&self, me: &Agent, mail: MailId, quote: &Quote) -> Option<Key> {
        let Quote::Message { holder, entry, .. } = quote else {
            return None;
        };
        // Mail sent from here is another chat's entry, and entry ids are per
        // chat: only its mail id names it.
        let key = if *holder == me.id {
            Key::Entry(*entry)
        } else {
            Key::Sent(mail)
        };
        // What the chip hides can still be jumped to.
        let hidden = self.filter != Filter::All
            && match key {
                Key::Entry(id) => me.transcript.iter().any(|entry| entry.id == id),
                _ => self.sent.iter().any(|row| row.mail == Some(mail)),
            };
        (hidden || self.keys.contains(&key)).then_some(key)
    }
}

/// The chat as a scrolling list that builds only the rows near the screen.
pub fn log<'a>(
    app: &'a App,
    project: &'a Project,
    agent: &'a Agent,
    speaker: &str,
    above: Option<El<'a>>,
    below: Vec<El<'a>>,
) -> El<'a> {
    let view = &app.chat_rows;
    let list = List::new(app, project, agent);
    let chips =
        filter::chips(&list.partners, &list.filter).map(|chips| column![chips, crate::ui::hline()]);
    let key_of = |at: usize| list.entry_key(at);
    let opened = |key: usize| app.steps_open.contains(&(agent.id, key));
    let heights = list.heights(view, agent.id);
    // Retry goes on the last answer in the chat on screen, off while the
    // agent works.
    let thread = (agent.role == Role::Chief).then(|| app.open_thread());
    let retry_on = crate::retry::target(project, agent, thread).map(|target| target.answer);
    // Edit goes on the user's last message in the chat on screen.
    let edit_on = crate::history::last(project, agent, thread);
    let retry = |entry: &Entry| match retry_on {
        Some(answer) if answer == entry.id && crate::retry::busy(agent) => Retry::Busy,
        Some(answer) if answer == entry.id => Retry::Ready(Message::RetryAnswer(agent.id, answer)),
        _ => Retry::None,
    };
    // What is under the messages scrolls too.
    let under = match view.height_of(agent.id, Key::Below) {
        Some(height) if !below.is_empty() => height + GAP + sp::S12,
        _ => sp::S12,
    };
    view.under.set(under);
    let mut shown = window::visible(&heights, GAP, view.from_end - under, view.height);
    // The search bar's match, and where it lands while it scrolls there.
    let found = view.search.current();
    // A jump needs the real heights of everything under its message.
    let jumping = view.jumping(agent.id);
    if let Some(at) = jumping.and_then(|key| list.keys.iter().position(|&k| k == key)) {
        shown = shown.start.min(at)..list.items.len();
    }

    let build = |at: usize| -> El<'a> {
        match list.items[at] {
            Item::Fold(first) => {
                let hidden: Vec<&Row> = list
                    .rows
                    .iter()
                    .zip(&list.folds)
                    .filter(|(_, fold)| **fold == Some(first))
                    .map(|(row, _)| row)
                    .collect();
                let key = key_of(first) | chatlog::TURN;
                tools::fold(&hidden, opened(key), Message::ToggleSteps(agent.id, key))
            }
            Item::Steps { from, to } => {
                let running = agent.busy && to == list.rows.len() && live_text(agent).is_empty();
                let key = key_of(from);
                tools::steps(
                    app,
                    &list.rows[from..to],
                    running,
                    opened(key),
                    Message::ToggleSteps(agent.id, key),
                )
            }
            Item::Entry(_) | Item::Sent(_) => {
                let Some(said) = list.row(&list.items[at]) else {
                    return Space::new().into();
                };
                let sent = matches!(said.id, Id::Sent(_));
                if let Some(entry) = said.entry
                    && let Some(asked) = &entry.question
                {
                    let words = question::text(entry);
                    let key = super::text::key(said.id, false, words);
                    let actions = message::actions_bar(words, view.texts.selected(key), None);
                    let shown = view.texts.show(key, words, Default::default());
                    let card =
                        question_card(shown, Space::new().into(), agent.id, entry, asked, speaker);
                    return hover::actions(card, actions, Side::Over);
                }
                if let Some(entry) = said.entry
                    && let Some(report) = &entry.report
                {
                    let key = entry.id as usize | chatlog::MORE;
                    let toggle = Message::ToggleSteps(agent.id, key);
                    let card =
                        update_card::view(entry, report, speaker, opened(key), toggle, false);
                    let actions = message::actions_bar(&entry.text, None, None);
                    return hover::actions(card, actions, Side::Over);
                }
                if let Some(entry) = said.entry
                    && entry.moved_to.is_some()
                {
                    return message::continued(entry);
                }
                if let Some(entry) = said.entry
                    && let Some(changes) = &entry.changes
                {
                    let block = diff::view(&view.diffs, agent.id, entry, changes);
                    let copy = diff::copy_text(changes);
                    let actions = message::actions_bar(&copy, None, None);
                    return hover::actions(block, actions, Side::Over);
                }
                if said.kind == Kind::System {
                    return message::note(&view.texts, said);
                }
                let key = said.entry.map_or(0, |entry| entry.id as usize) | chatlog::MORE;
                // Mail sent from here is in another chat, whose ids may be
                // the same as this one's.
                let key = if sent {
                    said.mail.unwrap_or_default() as usize | chatlog::MORE | chatlog::TURN
                } else {
                    key
                };
                let quote = said.reply_to.map(|mail| {
                    let quote = quoted(project, mail);
                    let target = list.target(agent, mail, &quote);
                    (quote, target)
                });
                let above = at.checked_sub(1).and_then(|at| list.row(&list.items[at]));
                let earlier = said
                    .entry
                    .filter(|entry| entry.replaced && !sent)
                    .map(|entry| {
                        let key = entry.id as usize | chatlog::EARLIER;
                        (opened(key), Message::ToggleSteps(agent.id, key))
                    });
                let look = Look {
                    project,
                    texts: &view.texts,
                    thumbs: &app.sent_thumbs,
                    stacked: above.is_some_and(|above| stacks(above, said)),
                    quote,
                    open: opened(key),
                    toggle: Message::ToggleSteps(agent.id, key),
                    movable: agent.role == crate::model::Role::Chief,
                    retry: said
                        .entry
                        .filter(|_| !sent)
                        .map_or(Retry::None, |entry| retry(entry)),
                    edit: said
                        .entry
                        .filter(|entry| !sent && Some(entry.id) == edit_on)
                        .map(|entry| Message::EditSent(agent.id, entry.id)),
                    earlier,
                };
                let mine = sent || said.sender == Party::Agent(&agent.name);
                message::view(look, said, mine)
            }
        }
    };
    let id = agent.id;
    let measured = |key: Key, content: El<'a>| -> El<'a> {
        let report = move |size: Size| Message::ChatMeasured(id, key, size.height);
        // The lines under the messages grow while the agent writes, also far
        // off screen: their height must always be told.
        let reach = if key == Key::Below {
            f32::INFINITY
        } else {
            window::OVER
        };
        sensor(content)
            .key((id, key))
            .anticipate(reach)
            .on_show(report)
            .on_resize(report)
            .into()
    };

    // One child for each thing, built or not, so that every widget keeps its
    // place, as in the old view. (iced's keyed column mixes up the states of
    // its widgets when rows leave one end and join the other.)
    let rows = (0..list.items.len()).map(|at| {
        if !shown.contains(&at) {
            return Space::new().height(heights[at]).into();
        }
        let key = list.keys[at];
        let tint = if found == Some(key) {
            FOUND_HERE.scale_alpha(alpha::WASH)
        } else if jumping == Some(key) {
            BLUE.scale_alpha(alpha::TINT)
        } else {
            Color::TRANSPARENT
        };
        let flash = container(build(at))
            .width(Fill)
            .style(panel(tint, tint, radius::LG));
        let item = container(flash).padding(Padding::ZERO.top(list.room(at)));
        measured(key, item.into())
    });
    let mut column = Column::new()
        .spacing(GAP)
        .padding([sp::S12, PAD])
        .extend(above)
        .extend(rows)
        .width(Fill);
    if !below.is_empty() {
        let below = Column::with_children(below).spacing(GAP).width(Fill);
        column = column.push(measured(Key::Below, below.into()));
    }
    // What came in below since the user scrolled up.
    let fresh = view
        .away
        .filter(|(id, _)| *id == agent.id)
        .map_or(0, |(_, since)| list.fresh(since));
    let list = scrollable(column)
        .id(LIST)
        .on_scroll(|at| Message::ChatScrolled(at.absolute_offset().y, at.bounds().height))
        .height(Fill)
        .width(Fill)
        .anchor_bottom();
    // Always two layers, so that the list keeps its state.
    let over: El<'a> = if view.from_end > AWAY {
        let label = match fresh {
            0 => words::JUMP_TO_LATEST.to_owned(),
            n => words::new_messages(n),
        };
        let back = button(
            row![
                icon(Icon::Down, icon_size::SM, TEXT),
                text(label).size(text_size::CAPTION).color(TEXT)
            ]
            .spacing(sp::S6)
            .align_y(Center),
        )
        .padding([sp::S6, sp::S12])
        .style(solid(mix(CARD, VIOLET, tint::EDGE)))
        .on_press(Message::Chat(Event::Latest));
        container(back)
            .center_x(Fill)
            .align_bottom(Fill)
            .padding(sp::S10)
            .into()
    } else {
        Space::new().into()
    };
    let bar = view.search.open.then(|| {
        let threads = agent.role == Role::Chief;
        column![search::bar(&view.search, threads), crate::ui::hline()]
    });
    column![bar, chips, stack![list, over]].into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelSpec;

    fn agent() -> Agent {
        let spec = ModelSpec::parse("claude:haiku").unwrap();
        Agent::new(1, "chief".into(), Role::Chief, spec, Default::default())
    }

    #[test]
    fn a_thread_shows_only_its_own_messages_and_every_message_has_one_home() {
        use crate::model::Thread;
        let mut project = crate::demo::state().projects.remove(0);
        let (open, over) = (project.cards[0].id, project.cards[1].id);
        project.cards[1].merged = true;
        let mut agent = agent();
        // Users' messages, so no turn folds another away.
        for words in ["general", "general 2", "card", "ended", "gone"] {
            agent.push(Who::User, words);
        }
        agent.transcript[2].thread = Thread::Card(open);
        agent.transcript[3].thread = Thread::Card(over);
        agent.transcript[4].thread = Thread::Card(u64::MAX);
        let rows = rows_of(&agent, 0);
        let folds = tools::folds(&rows, None);
        let all = |project: &Project, keep| {
            let mut list = items(&rows, &[], &folds, |_| false);
            in_thread(&mut list, &rows, &[], project, keep);
            list
        };
        // The messages of a deleted card are General's; an ended card keeps
        // its own (archived) thread.
        let entries = |a: Vec<Item>| {
            a.into_iter()
                .filter(|i| matches!(i, Item::Entry(_)))
                .count()
        };
        assert_eq!(entries(all(&project, Thread::General)), 3);
        assert_eq!(all(&project, Thread::Card(open)), [Item::Entry(2)]);
        assert_eq!(all(&project, Thread::Card(over)), [Item::Entry(3)]);
        // A card over in data from before archived threads: General's.
        project.talk_in_general = Some([over].into());
        assert_eq!(entries(all(&project, Thread::General)), 4);
        assert_eq!(entries(all(&project, Thread::Card(over))), 0);
        assert_eq!(entries(all(&project, Thread::Card(open))) + 4, 5);
    }

    #[test]
    fn steps_are_one_item_and_a_folded_turn_hides_its_entries() {
        let mut agent = agent();
        agent.push(Who::User, "do it");
        agent.push(Who::Tool, "Reading a");
        agent.push(Who::Tool, "Reading b");
        agent.push(Who::Agent, "Done.");
        let rows = rows_of(&agent, 0);
        let folds = tools::folds(&rows, None);
        assert_eq!(
            items(&rows, &[], &folds, |_| false),
            [Item::Entry(0), Item::Fold(1), Item::Entry(3)]
        );
        assert_eq!(
            items(&rows, &[], &folds, |_| true),
            [
                Item::Entry(0),
                Item::Fold(1),
                Item::Steps { from: 1, to: 3 },
                Item::Entry(3)
            ]
        );
        // Sent mail stands where it was sent, also in a run of steps and
        // after the newest entry; a fold does not hide it.
        assert_eq!(
            items(&rows, &[2, 4], &folds, |_| true),
            [
                Item::Entry(0),
                Item::Fold(1),
                Item::Steps { from: 1, to: 2 },
                Item::Sent(0),
                Item::Steps { from: 2, to: 3 },
                Item::Entry(3),
                Item::Sent(1)
            ]
        );
        assert_eq!(
            items(&rows, &[2], &folds, |_| false),
            [Item::Entry(0), Item::Fold(1), Item::Sent(0), Item::Entry(3)]
        );
    }

    #[test]
    fn sent_mail_is_placed_by_its_time_and_stacks_within_a_few_minutes() {
        let mut agent = agent();
        for at in [100, 200] {
            agent.push(Who::From("lead:web".into()), "hi");
            agent.transcript.last_mut().unwrap().at = at;
        }
        let rows = rows_of(&agent, 0);
        let mut sent = rows_of(&agent, 0);
        sent[0].at = 50;
        sent[1].at = 150;
        assert_eq!(places(&agent.transcript, &mut sent, false), [0, 1]);
        // Older entries are not shown, so neither is the mail before them.
        assert_eq!(places(&agent.transcript, &mut sent, true), [1]);

        let mut next = rows_of(&agent, 0).pop().unwrap();
        next.at = rows[1].at + TOGETHER - 1;
        assert!(stacks(&rows[1], &next));
        next.at += 1;
        assert!(!stacks(&rows[1], &next));
        next.at = rows[1].at;
        next.reply_to = Some(1);
        assert!(!stacks(&rows[1], &next));
    }

    #[test]
    fn messages_group_by_sender_and_a_new_group_gets_room() {
        use crate::model::Thread;
        let mut agent = agent();
        agent.push(Who::User, "first");
        agent.push(Who::User, "second");
        agent.push(Who::Agent, "answer");
        agent.push(Who::Agent, "more");
        agent.push(Who::From("lead:web".into()), "report");
        agent.push(Who::From("lead:web".into()), "and more");
        agent.push(Who::From("lead:api".into()), "other lead");
        agent.push(Who::System, "a note");
        agent.push(Who::Agent, "after the note");
        agent.push(Who::Agent, "in a card's thread");
        agent.transcript[9].thread = Thread::Card(7);
        let rows = rows_of(&agent, 0);
        let heads: Vec<bool> = rows
            .iter()
            .enumerate()
            .map(|(at, row)| at == 0 || !stacks(&rows[at - 1], row))
            .collect();
        // A header over each group: one sender, one receiver, one thread.
        assert_eq!(
            heads,
            [
                true, false, true, false, true, false, true, true, true, true
            ]
        );
        // A gap of five minutes, a different recipient and a reply each
        // break a group even when the sender has not changed.
        let app = crate::tests::test_app();
        let mut project = crate::demo::state().projects.remove(0);
        project.agents.clear();
        let mut mail = self::agent();
        for at in [1, 2, 2 + TOGETHER, 3 + TOGETHER, 4 + TOGETHER] {
            mail.push(Who::From("lead:web".into()), "hi");
            mail.transcript.last_mut().unwrap().at = at;
        }
        mail.transcript[4].reply_to = Some(1);
        let mut list = List::new(&app, &project, &mail);
        list.rows[3].receiver = Party::Agent("other");
        list.rows[4].receiver = Party::Agent("other");
        let rooms: Vec<_> = (0..list.items.len()).map(|at| list.room(at)).collect();
        assert_eq!(rooms, [0.0, 0.0, ROOM, ROOM, ROOM]);
        list.rows[0].at = 0;
        assert_eq!(list.room(1), ROOM, "an unknown time cannot be grouped");
        // Steps are the agent at work: the answer under them is not set
        // apart, and the steps are set apart from the user.
        let mut busy = self::agent();
        busy.push(Who::User, "go");
        busy.push(Who::Tool, "Reading a");
        busy.push(Who::Agent, "Done.");
        let list = List::new(&app, &project, &busy);
        let rooms: Vec<_> = (0..list.items.len()).map(|at| list.room(at)).collect();
        assert_eq!(rooms, [0.0, ROOM, 0.0]);
    }

    #[test]
    fn a_grouped_arabic_reply_keeps_its_quote_and_thread_recipient() {
        use crate::model::Thread;
        use iced_test::Simulator;
        use iced_test::selector::Candidate;
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let project = &mut app.state.projects[0];
        let thread = Thread::Card(project.cards[0].id);
        let chief = &mut project.agents[0];
        chief.transcript.clear();
        chief.push(Who::User, "أول رسالة");
        chief.push(Who::User, "> افتح الملف\n\nراجع الإصدار 42");
        for entry in &mut chief.transcript {
            entry.thread = thread;
        }
        app.selected = Some(chief.id);
        app.thread_project = project.key;
        app.thread = thread;
        app.chat_rows.height = 800.0;
        sync(&mut app);
        assert!(app.chat_rows.texts.holds("راجع الإصدار 42"));
        let (project, agent) = shown(&app).unwrap();
        let chat = log(&app, project, agent, "Orchestrator", None, Vec::new());
        let size = Size::new(crate::layout::CHAT_MIN, 800.0);
        let mut screen = Simulator::with_size(iced::Settings::default(), size, chat);
        screen.find("افتح الملف").expect("quote above the reply");
        screen.find("→ Orchestrator").expect("thread recipient");
        let mut headers = 0;
        let _ = screen.find(|c: Candidate<'_>| -> Option<()> {
            if let Candidate::Text { content: "You", .. } = c {
                headers += 1;
            }
            None
        });
        assert_eq!(headers, 1);
    }

    /// Headless: in the demo orchestrator's chat, the lead's report is a card
    /// set in from the chat's edge, while the orchestrator's own answer lies
    /// on the chat, and its action bar is hidden until hover or Tab.
    #[test]
    fn a_report_renders_as_a_card_apart_from_the_answers() {
        use iced_test::Simulator;
        use iced_test::selector::Candidate;
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let chief = &mut app.state.projects[0].agents[0];
        chief.transcript.clear();
        chief.push(Who::User, "Add gift cards.");
        chief.push(Who::Agent, "I have briefed the api lead.");
        chief.push(Who::From("lead:api".into()), "Endpoints are merged.");
        chief.push(Who::Agent, "API is done.");
        chief.push(Who::Agent, "Web is next.");
        app.selected = Some(chief.id);
        // Tall enough that every row is built.
        app.chat_rows.height = 4000.0;
        sync(&mut app);
        let (project, agent) = shown(&app).unwrap();
        let log = log(&app, project, agent, "Orchestrator", None, Vec::new());
        let size = iced::Size::new(900.0, 4000.0);
        let mut screen = Simulator::with_size(iced::Settings::default(), size, log);
        let mut left_of = |wanted: &'static str| {
            let mut found = Vec::new();
            let _ = screen.find(|c: Candidate<'_>| -> Option<()> {
                if let Candidate::Text {
                    content, bounds, ..
                } = c
                    && content == wanted
                {
                    found.push(bounds.x);
                }
                None
            });
            found
        };
        // The answer and report headers, including the mail recipient.
        let answer = left_of("Orchestrator");
        let report = left_of("Team lead · api");
        assert!(!answer.is_empty() && !report.is_empty());
        assert!(!left_of("→ Orchestrator").is_empty(), "mail says whom");
        assert!(
            report[0] >= answer[0] + sp::S12 - 0.5,
            "the report is a card, set in: {report:?} vs {answer:?}"
        );
        // Grouping: a header over the answer before the report and one over
        // the two answers after it, which share theirs.
        assert_eq!(answer.len(), 2, "{answer:?}");
    }

    #[test]
    fn what_is_read_stays_put_and_the_users_message_is_shown() {
        let mut app = crate::tests::test_app();
        app.state.projects = vec![crate::demo::state().projects.remove(0)];
        app.state.current = Some(0);
        app.selected = Some(app.state.projects[0].agents[0].id);
        let from_end = |app: &App| app.chat_rows.from_end;
        let say = |app: &mut App, who| {
            app.state.projects[0].agents[0].push(who, "more");
        };
        // At the newest end the list follows by itself.
        say(&mut app, Who::Agent);
        let _ = keep(&mut app);
        assert_eq!(from_end(&app), 0.0);
        // Scrolled up: nothing moves until something is added below.
        app.chat_rows.from_end = 500.0;
        let _ = keep(&mut app);
        let _ = keep(&mut app);
        assert_eq!(from_end(&app), 500.0);
        say(&mut app, Who::From("lead:web".to_owned()));
        let _ = keep(&mut app);
        let after = from_end(&app);
        assert!(after > 500.0);
        // A reply under that moves the place too.
        say(&mut app, Who::Agent);
        let _ = keep(&mut app);
        assert!(from_end(&app) > after);
        say(&mut app, Who::User);
        let _ = keep(&mut app);
        assert_eq!(from_end(&app), 0.0);
    }

    /// An app on the demo's chief, scrolled up 500 while a turn runs.
    fn live_app() -> App {
        let mut app = crate::tests::test_app();
        app.state.projects = vec![crate::demo::state().projects.remove(0)];
        app.state.current = Some(0);
        let chief = &mut app.state.projects[0].agents[0];
        chief.push(Who::User, "go");
        chief.busy = true;
        chief.turn_started = chief.transcript.last().unwrap().at;
        app.selected = Some(chief.id);
        app.chat_rows.from_end = 500.0;
        app
    }

    #[test]
    fn a_live_turn_does_not_move_what_is_read() {
        let mut app = live_app();
        let id = app.selected.unwrap();
        let from_end = |app: &App| app.chat_rows.from_end;
        let grow = |app: &mut App, height| {
            app.chat_rows.measured(id, Key::Below, height);
            let _ = keep(app);
        };
        grow(&mut app, 100.0);
        let start = from_end(&app);
        app.state.projects[0].agents[0].live = "words".into();
        grow(&mut app, 300.0);
        assert_eq!(from_end(&app), start + 200.0);
        // The turn ends: the lines go, and the reply takes their place.
        let chief = &mut app.state.projects[0].agents[0];
        chief.busy = false;
        chief.live.clear();
        chief.push(Who::Agent, "words");
        // The reply follows the user's message: a new speaker, with room.
        let reply = guess(rows_of(chief, 0).last().unwrap()) + ROOM;
        let _ = keep(&mut app);
        assert_eq!(from_end(&app), start + 200.0 - 300.0 + reply);
    }

    #[test]
    fn a_fold_opened_while_scrolled_up_stays_where_it_is() {
        let mut app = live_app();
        let chief = &mut app.state.projects[0].agents[0];
        let id = chief.id;
        chief.push(Who::Tool, "Reading a");
        chief.push(Who::Agent, "Done.");
        let first = chief.transcript[chief.transcript.len() - 2].id as usize;
        chief.busy = false;
        chief.push(Who::User, "thanks");
        let _ = keep(&mut app);
        let fold = first | chatlog::TURN;
        hold(&mut app, fold);
        app.steps_open.insert((id, fold));
        let _ = keep(&mut app);
        // The steps showed under the row, so the view moved down with them, and
        // the older message of the user does not send it to the end.
        assert_eq!(app.chat_rows.from_end, 500.0 + 34.0 + GAP);
    }

    /// An app on a lead that has mail with the chief and with another lead.
    fn lead_app() -> (App, AgentId, String) {
        let mut app = crate::tests::test_app();
        let mut project = crate::demo::state().projects.remove(0);
        let lead = project.agents[1].id;
        let other = project.agents[2].name.clone();
        project.agents[1].transcript.clear();
        project.deliver(lead, "chief", "Build it");
        project.deliver(lead, &other, "Help");
        app.state.projects = vec![project];
        app.state.current = Some(0);
        app.selected = Some(lead);
        (app, lead, other)
    }

    fn listed(app: &App) -> usize {
        let (project, agent) = shown(app).unwrap();
        List::new(app, project, agent).items.len()
    }

    #[test]
    fn each_chat_keeps_its_own_filter() {
        let (mut app, lead, other) = lead_app();
        let chief = app.state.projects[0].agents[0].id;
        app.chat_rows.narrow(lead, Filter::With(other.clone()));
        app.chat_rows.narrow(chief, Filter::Me);
        assert_eq!(*app.chat_rows.filter_of(lead), Filter::With(other));
        assert_eq!(listed(&app), 1);
        app.chat_rows.show_mine(lead);
        assert_eq!(*app.chat_rows.filter_of(lead), Filter::All);
        assert_eq!(*app.chat_rows.filter_of(chief), Filter::Me);
    }

    #[test]
    fn a_filter_without_its_chip_is_dropped() {
        let (mut app, lead, _) = lead_app();
        app.chat_rows
            .narrow(lead, Filter::With("worker:99".to_owned()));
        assert_eq!(listed(&app), 2);
        sync(&mut app);
        assert_eq!(*app.chat_rows.filter_of(lead), Filter::All);
        // No mail at all, so no chips and nothing to narrow to.
        app.state.projects[0].agents[1].transcript.clear();
        app.chat_rows.narrow(lead, Filter::Me);
        sync(&mut app);
        assert_eq!(*app.chat_rows.filter_of(lead), Filter::All);
    }

    #[test]
    fn a_quote_the_filter_hides_is_jumped_to_in_all() {
        let (mut app, lead, other) = lead_app();
        let asked = app.state.projects[0].agents[1].transcript[0].id;
        app.chat_rows.narrow(lead, Filter::With(other));
        let _ = update(&mut app, Event::Jump(Key::Entry(asked)));
        assert_eq!(*app.chat_rows.filter_of(lead), Filter::All);
        assert_eq!(app.chat_rows.jumping(lead), Some(Key::Entry(asked)));
    }

    /// The demo orchestrator's chat, with `say` as its messages, and the
    /// search bar open on `words`.
    fn searching(say: &[(Who, &str)], words: &str) -> App {
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let chief = &mut app.state.projects[0].agents[0];
        chief.transcript.clear();
        for (who, words) in say {
            chief.push(who.clone(), *words);
        }
        app.selected = Some(chief.id);
        app.chat_rows.height = 800.0;
        let find = |find| Message::Chat(Event::Find(find));
        let _ = app.update(find(Find::Open));
        let _ = app.update(find(Find::Query(words.to_owned())));
        app
    }

    #[test]
    fn the_chat_is_read_once_and_never_on_drawing() {
        use iced_test::Simulator;
        let built = || search::BUILT.with(|n| n.get());
        let said = [(Who::User, "a gift"), (Who::Agent, "two gift cards")];
        let mut app = searching(&said, "GIFT");
        assert_eq!(app.chat_rows.search.count(), (Some(2), 2));
        let before = built();
        // Updates and drawings that change no message read nothing.
        for _ in 0..5 {
            let _ = app.update(Message::ChatScrolled(0.0, 800.0));
            let (project, agent) = shown(&app).unwrap();
            let chat = log(&app, project, agent, "Orchestrator", None, Vec::new());
            let size = Size::new(crate::layout::CHAT_MIN, 800.0);
            let mut screen = Simulator::with_size(iced::Settings::default(), size, chat);
            screen.find("2 of 2").expect("the count in the bar");
        }
        assert_eq!(built(), before);
        // A new message is read, and found.
        app.state.projects[0].agents[0].push(Who::Agent, "one more gift");
        let _ = app.update(Message::ChatScrolled(0.0, 800.0));
        assert_eq!(built(), before + 1);
        assert_eq!(app.chat_rows.search.count().1, 3);
        // Typing scans what was read; it reads nothing again.
        let _ = app.update(Message::Chat(Event::Find(Find::Query("cards".into()))));
        assert_eq!(built(), before + 1);
        assert_eq!(app.chat_rows.search.count(), (Some(1), 1));
    }

    #[test]
    fn a_match_opens_the_turn_and_the_long_message_it_is_in() {
        let list: String = (1..=45).map(|n| format!("- Check {n}\n")).collect();
        let long = format!("**Checklist**\n{list}");
        let said = [
            (Who::User, "go"),
            (Who::Agent, "first thoughts about zebras"),
            (Who::Tool, "Reading a"),
            (Who::Agent, long.as_str()),
        ];
        let mut app = searching(&said, "zebra");
        let chief = &app.state.projects[0].agents[0];
        let (id, thoughts, long) = (chief.id, chief.transcript[1].id, chief.transcript[3].id);
        assert_eq!(app.chat_rows.search.count(), (Some(1), 1));
        // The finished turn folded the thoughts away: the search opens it.
        assert!(
            app.steps_open
                .contains(&(id, thoughts as usize | chatlog::TURN))
        );
        assert_eq!(app.chat_rows.jumping(id), Some(Key::Entry(thoughts)));
        assert_eq!(app.chat_rows.search.current(), Some(Key::Entry(thoughts)));
        // A match in the first lines of a long reply leaves it cut.
        let more = (id, long as usize | chatlog::MORE);
        let _ = app.update(Message::Chat(Event::Find(Find::Query("checklist".into()))));
        assert_eq!(app.chat_rows.search.count(), (Some(1), 1));
        assert!(!app.steps_open.contains(&more));
        // One past them shows all of it.
        let _ = app.update(Message::Chat(Event::Find(Find::Query("check 45".into()))));
        assert_eq!(app.chat_rows.search.count(), (Some(1), 1));
        assert!(app.steps_open.contains(&more));
    }

    #[test]
    fn all_threads_finds_the_other_threads_and_opens_them() {
        let mut app = searching(&[(Who::User, "hello"), (Who::User, "hello card")], "");
        let card = app.state.projects[0].cards[0].id;
        app.state.projects[0].agents[0].transcript[1].thread = Thread::Card(card);
        let find = |find| Message::Chat(Event::Find(find));
        let _ = app.update(find(Find::Close));
        let _ = app.update(find(Find::Open));
        assert_eq!(app.chat_rows.search.query, "", "the words stay");
        let _ = app.update(find(Find::Query("hello".into())));
        // The open thread only: General.
        assert_eq!(app.chat_rows.search.count(), (Some(1), 1));
        let _ = app.update(find(Find::Everywhere(true)));
        assert_eq!(app.chat_rows.search.count(), (Some(1), 2));
        let _ = app.update(find(Find::Next));
        assert_eq!(app.chat_rows.search.count().0, Some(2));
        assert_eq!(
            app.open_thread(),
            Thread::Card(card),
            "the card's thread opened"
        );
        let _ = app.update(find(Find::Next));
        assert_eq!(app.open_thread(), Thread::General);
        assert_eq!(
            app.chat_rows.search.count().0,
            Some(1),
            "round to the oldest"
        );
    }

    #[test]
    fn a_search_leaves_the_threads_it_passes_unread() {
        let mut app = searching(&[(Who::Agent, "hello"), (Who::Agent, "hello card")], "");
        let card = app.state.projects[0].cards[0].id;
        app.state.projects[0].agents[0].transcript[1].thread = Thread::Card(card);
        let unread = |app: &App| {
            let project = &app.state.projects[0];
            project.chief().unwrap().unread(project, Thread::Card(card))
        };
        assert_eq!(unread(&app), 1);
        let find = |find| Message::Chat(Event::Find(find));
        let _ = app.update(find(Find::Everywhere(true)));
        let _ = app.update(find(Find::Query("card".into())));
        assert_eq!(app.open_thread(), Thread::Card(card), "shown there");
        // Another word lands in General: the card was only passed.
        let _ = app.update(find(Find::Query("hell".into())));
        let _ = app.update(find(Find::Query("hello".into())));
        let _ = app.update(find(Find::Next));
        assert_eq!(app.open_thread(), Thread::General);
        assert_eq!(unread(&app), 1, "not read, only passed");
    }

    #[test]
    fn a_quote_of_sent_mail_goes_to_that_mail() {
        let mut project = crate::demo::state().projects.remove(0);
        let (one, two) = (project.agents[1].id, project.agents[2].id);
        project.deliver(one, "chief", "For the first");
        let first = project.last_mail;
        project.deliver(two, "chief", "For the second");
        let second = project.last_mail;
        // The two receivers number their entries alike.
        let ids = [1, 2].map(|at| project.agents[at].transcript.last().unwrap().id);
        assert_eq!(ids[0], ids[1]);
        let app = crate::tests::test_app();
        let chief = &project.agents[0];
        let list = List::new(&app, &project, chief);
        for mail in [first, second] {
            let found = list.target(chief, mail, &quoted(&project, mail));
            assert_eq!(found, Some(Key::Sent(mail)));
        }
    }

    /// The demo orchestrator's chat with `count` questions and answers, the
    /// first answer about zebras, opened at its newest end on a screen 800
    /// tall. Each answer ends its turn, so none is folded away. (A chat keeps
    /// at most 400 entries.)
    fn long_chat(count: usize) -> App {
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let chief = &mut app.state.projects[0].agents[0];
        chief.transcript.clear();
        chief.busy = false;
        for n in 0..count {
            let topic = if n == 0 { "zebras" } else { "the plan" };
            chief.push(Who::User, format!("Question {n}"));
            chief.push(Who::Agent, format!("Answer {n} about {topic}."));
        }
        app.selected = Some(chief.id);
        let _ = app.update(Message::ChatScrolled(0.0, 800.0));
        app
    }

    /// The text key of answer `n` of `long_chat`.
    fn answer(app: &App, n: usize) -> u64 {
        let entry = &app.state.projects[0].agents[0].transcript[2 * n + 1];
        super::super::text::key(Id::Entry(entry.id), false, &entry.text)
    }

    /// Whether the words of answer `n` of `long_chat` are made.
    fn made(app: &App, n: usize) -> bool {
        app.chat_rows.texts.has(answer(app, n))
    }

    #[test]
    fn only_the_messages_near_the_screen_get_their_words_made() {
        let before = super::super::text::MADE.with(|n| n.get());
        let mut app = long_chat(200);
        let made_now = |app: &App| app.chat_rows.texts.made();
        // The newest end and some room above it; not the whole chat.
        assert!(made(&app, 199));
        assert!(!made(&app, 0));
        let near = made_now(&app);
        assert!((10..120).contains(&near), "{near} made");
        let opened = super::super::text::MADE.with(|n| n.get()) - before;
        assert_eq!(opened, near, "nothing else was made on the way");
        // Updates that move nothing make nothing.
        for _ in 0..3 {
            let _ = app.update(Message::ChatScrolled(0.0, 800.0));
            let _ = app.update(Message::Mouse(iced::mouse::Event::CursorMoved {
                position: iced::Point::new(10.0, 10.0),
            }));
        }
        let still = super::super::text::MADE.with(|n| n.get()) - before;
        assert_eq!(still, opened);
        // Scrolled to the oldest end: its words are made, the newest go.
        let _ = app.update(Message::ChatScrolled(1.0e6, 800.0));
        assert!(made(&app, 0));
        assert!(!made(&app, 199));
        assert!(made_now(&app) < 120);
        // And back to the newest.
        let _ = app.update(Message::Chat(Event::Latest));
        assert!(made(&app, 199));
        assert!(!made(&app, 0));
    }

    #[test]
    fn rows_keep_their_heights_when_scrolled_away_and_back() {
        let mut app = long_chat(200);
        let (project, chief) = shown(&app).unwrap();
        let id = chief.id;
        let list = List::new(&app, project, chief);
        // The rows built at the newest end come out 57 tall.
        let near = window::visible(&list.heights(&app.chat_rows, id), GAP, 0.0, 800.0);
        let keys: Vec<Key> = list.keys[near.clone()].to_vec();
        drop(list);
        for &key in &keys {
            let _ = app.update(Message::ChatMeasured(id, key, 57.0));
        }
        let heights = |app: &App| {
            let (project, chief) = shown(app).unwrap();
            List::new(app, project, chief).heights(&app.chat_rows, id)
        };
        let first = heights(&app);
        let near = window::visible(&first, GAP, 0.0, 800.0);
        // To the oldest end and back: the words were dropped and made again,
        // and every height is what it was.
        let _ = app.update(Message::ChatScrolled(1.0e6, 800.0));
        assert!(!made(&app, 199));
        let _ = app.update(Message::Chat(Event::Latest));
        assert!(made(&app, 199));
        assert_eq!(heights(&app), first);
        for &key in &keys {
            assert_eq!(app.chat_rows.height_of(id, key), Some(57.0));
        }
        // The same rows are built where they were, with nothing moved.
        let again = window::visible(&heights(&app), GAP, 0.0, 800.0);
        assert_eq!(again, near);
    }

    #[test]
    fn a_match_far_up_a_long_chat_is_made_marked_and_jumped_to() {
        let mut app = long_chat(200);
        let first = app.state.projects[0].agents[0].transcript[1].id;
        assert!(!made(&app, 0));
        let find = |find| Message::Chat(Event::Find(find));
        let _ = app.update(find(Find::Open));
        let _ = app.update(find(Find::Query("zebra".into())));
        // Found without its words on screen, and jumped to.
        assert_eq!(app.chat_rows.search.count(), (Some(1), 1));
        let id = app.selected.unwrap();
        assert_eq!(app.chat_rows.jumping(id), Some(Key::Entry(first)));
        // The words under it are made for the jump, and the match is marked.
        assert!(made(&app, 0));
        assert!(made(&app, 100));
        let key = answer(&app, 0);
        assert_eq!(app.chat_rows.texts.found(key).len(), 1);
        // The jump is over and the user goes to the newest end: the words go.
        app.chat_rows.jump = None;
        let _ = app.update(Message::Chat(Event::Latest));
        assert!(!made(&app, 0));
        // Scrolled back up, the words are made again, still marked.
        let _ = app.update(Message::ChatScrolled(1.0e6, 800.0));
        assert!(made(&app, 0));
        assert_eq!(app.chat_rows.texts.found(key).len(), 1);
    }

    #[test]
    fn a_turn_starting_or_ending_looks_at_the_words_near_the_screen_again() {
        let mut app = long_chat(200);
        let before = app.chat_rows.made;
        assert!(before.is_some());
        // The turns fold when the agent stops: what is listed moves.
        app.state.projects[0].agents[0].busy = true;
        sync(&mut app);
        assert_ne!(app.chat_rows.made, before);
    }

    #[test]
    fn a_selection_stays_when_its_message_scrolls_far_away() {
        let mut app = long_chat(200);
        let key = answer(&app, 199);
        let select = Action::Select(iced::widget::text_editor::Motion::Right);
        let _ = app.update(Message::Chat(Event::Select(key, 0, 0, select)));
        assert_eq!(app.chat_rows.texts.selected(key), Some("A"));
        let _ = app.update(Message::ChatScrolled(1.0e6, 800.0));
        assert!(made(&app, 0));
        assert_eq!(app.chat_rows.texts.selected(key), Some("A"));
    }
}
