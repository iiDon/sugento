//! The command palette (Ctrl+K, Cmd+K on a Mac) and the jump to the next
//! thing that needs the user (Ctrl+J).
//!
//! The palette is one search box over projects, tasks, agents, the
//! settings pages and each setting on them, and the common actions. Each
//! result only sends messages the app already has, so nothing here does
//! the work a second time.
//!
//! The list is built once, when the palette opens. Typing scores the same
//! list again without making new text, so it stays quick with hundreds of
//! cards, and only the few rows on screen are drawn.

use std::cmp::Reverse;
use std::ops::Range;

use iced::widget::text::{Span, Wrapping};
use iced::widget::{
    Column, button, column, container, mouse_area, opaque, rich_text, row, rule, space, span, text,
    text_input,
};
use iced::{Background, Border, Center, Color, Element, Fill, Font, Padding, Task, Theme};

use crate::icons::{Icon, icon, provider_mark};
use crate::model::{AgentId, Card, Kind, Project, Provider, Role};
use crate::shortcuts::{Shortcut, modifier};
use crate::style::{
    CARD, GREEN, LINE, MUTED, ORANGE, RED, TEXT, TEXT_2, VIOLET, alpha, icon_size, input, line,
    mark, nav, panel, radius, semibold, sheet, sp, text_size, wash,
};
use crate::{App, Message, Side, digest, question, status, words};

/// The search box, so the palette can give it the keyboard when it opens.
pub const ID: &str = "command-palette";
/// The most results kept for one search. More than this means the search
/// should be longer, not the list.
const MOST: usize = 50;
/// The rows on screen at once. Up and Down move the window over the rest.
pub const ROWS: usize = 8;
const WIDTH: f32 = 640.0;
/// How far down the window the palette sits: high, so the results grow
/// down from where the eye already is.
const TOP: f32 = 96.0;

/// What a result does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Go {
    /// Open a project, by its key.
    Project(u64),
    /// Open a task's popup: project key and card id.
    Card(u64, u64),
    /// Open the orchestrator or team lead popup, or a worker's chat.
    Agent(u64, AgentId),
    /// Jump to the open question, just like the sidebar's Reply button.
    Question(u64, AgentId),
    /// Try a stuck task again, by its worker.
    Retry(u64, AgentId),
    /// Open the archived thread of a closed card: project key and card id.
    Thread(u64, u64),
    /// A page of the settings, by its place.
    Page(usize),
    Do(Act),
}

impl Go {
    /// The key of the project the result is in, if it is in one.
    fn project(self) -> Option<u64> {
        match self {
            Go::Project(key)
            | Go::Card(key, _)
            | Go::Agent(key, _)
            | Go::Question(key, _)
            | Go::Retry(key, _)
            | Go::Thread(key, _) => Some(key),
            Go::Page(_) | Go::Do(_) => None,
        }
    }

    // The board can change while a search is open. Recheck only the rows
    // being shown, and the chosen target before dispatching its messages.
    fn available(self, app: &App) -> bool {
        let project = |key| app.state.projects.iter().find(|p| p.key == key);
        match self {
            Go::Project(key) => project(key).is_some(),
            Go::Card(key, id) => project(key).is_some_and(|p| p.cards.iter().any(|c| c.id == id)),
            Go::Agent(key, id) => project(key).and_then(|p| p.agent(id)).is_some(),
            Go::Thread(key, id) => {
                project(key).is_some_and(|p| p.chief().is_some() && p.is_archived_thread(id))
            }
            Go::Question(key, id) => project(key)
                .and_then(|p| p.agent(id))
                .and_then(question::pending)
                .is_some(),
            Go::Retry(key, id) => {
                !app.is_demo()
                    && project(key).is_some_and(|p| {
                        p.cards
                            .iter()
                            .find(|c| c.worker == id)
                            .and_then(|c| retry_state(p, c))
                            .is_some()
                    })
            }
            Go::Do(Act::Next) => app.state.projects.iter().any(|p| {
                p.cards.iter().any(|c| your_call(p, c))
                    || p.agents.iter().any(|a| {
                        !matches!(a.role, Role::Worker { .. }) && question::pending(a).is_some()
                    })
            }),
            Go::Do(Act::NewProject | Act::Refresh) => !app.is_demo(),
            Go::Do(Act::Keys) => true,
            Go::Page(_) | Go::Do(_) => app.project().is_some(),
        }
    }
}

/// The common actions: each one is a message (or shortcut) the app has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Next,
    NewProject,
    Settings,
    Boards,
    Plan,
    Map,
    Fit,
    Refresh,
    Chat,
    Sidebar,
    Keys,
}

/// One result.
#[derive(Clone, Debug)]
pub struct Item {
    pub go: Go,
    pub icon: Icon,
    pub tint: Color,
    pub title: String,
    /// Shown after the title, quieter: the number, the repo, the project.
    pub detail: String,
    /// The tool an agent runs on: its mark goes before the detail.
    pub tool: Option<Provider>,
    /// What Enter does.
    pub hint: &'static str,
    /// An issue or pull request number the search finds too.
    pub number: Option<u64>,
    /// The key that does the same with Ctrl (Cmd on a Mac), if any.
    pub key: Option<&'static str>,
    /// Added to the score: what needs the user wins a near tie.
    pub boost: i32,
}

#[derive(Debug, Clone)]
pub enum Msg {
    /// The search text changed.
    Query(String),
    /// Up (-1) or Down (1).
    Move(i32),
    /// The mouse is on this result.
    Pick(usize),
    /// Enter (`None`, the picked result) or a click on a result.
    Run(Option<Go>),
    Close,
}

#[derive(Default)]
pub struct Palette {
    pub open: bool,
    pub query: String,
    items: Vec<Item>,
    /// Best first. The item index breaks ties in the original order.
    hits: Vec<(Reverse<i32>, usize)>,
    /// The picked result, as a place in `hits`.
    pub picked: usize,
    /// The first result on screen.
    top: usize,
    /// Where Ctrl+J went last, so the next press goes on from there.
    pub jumped: Option<Go>,
}

impl Palette {
    /// Opens with these results, and the search box empty.
    pub fn show(&mut self, items: Vec<Item>) {
        self.open = true;
        self.query.clear();
        self.items = items;
        self.filter();
    }

    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.items.clear();
        self.hits.clear();
        self.picked = 0;
        self.top = 0;
    }

    pub fn search(&mut self, query: String) {
        self.query = query;
        self.filter();
    }

    /// Scores every item against the search. Ties keep the list's order.
    fn filter(&mut self) {
        self.hits.clear();
        self.hits.reserve(MOST);
        // Reuse a bounded buffer, even when every task matches.
        if self.query.trim().is_empty() {
            self.hits
                .extend((0..self.items.len().min(MOST)).map(|at| (Reverse(0), at)));
        } else {
            for (at, item) in self.items.iter().enumerate() {
                let Some(score) = rank(&self.query, item) else {
                    continue;
                };
                let hit = (Reverse(score), at);
                let place = self.hits.partition_point(|other| *other < hit);
                if place < MOST {
                    if self.hits.len() == MOST {
                        self.hits.pop();
                    }
                    self.hits.insert(place, hit);
                }
            }
        }
        self.picked = 0;
        self.top = 0;
    }

    /// Up or Down. The ends wrap around, as in Linear.
    pub fn step(&mut self, by: i32) {
        let count = self.hits.len() as i64;
        if count == 0 {
            return;
        }
        self.picked = (self.picked as i64 + by as i64).rem_euclid(count) as usize;
        if self.picked < self.top {
            self.top = self.picked;
        } else if self.picked >= self.top + ROWS {
            self.top = self.picked + 1 - ROWS;
        }
    }

    /// The mouse moved onto a row.
    pub fn pick(&mut self, at: usize) {
        if at < self.hits.len() {
            self.picked = at;
        }
    }

    /// The result at this place, or the picked one.
    pub fn chosen(&self, at: Option<usize>) -> Option<Go> {
        let (_, hit) = self.hits.get(at.unwrap_or(self.picked))?;
        Some(self.items[*hit].go)
    }

    /// How many results the search has.
    pub fn count(&self) -> usize {
        self.hits.len()
    }

    /// The results on screen: their place in the results, and the item.
    pub fn rows(&self) -> impl Iterator<Item = (usize, &Item)> {
        self.hits
            .iter()
            .enumerate()
            .skip(self.top)
            .take(ROWS)
            .map(|(at, (_, hit))| (at, &self.items[*hit]))
    }
}

// ---------------------------------------------------------------- matching

/// The same letter, big or small.
fn same(a: char, b: char) -> bool {
    a == b || a.eq_ignore_ascii_case(&b) || (!a.is_ascii() && a.to_lowercase().eq(b.to_lowercase()))
}

/// Does a word start at this letter? After a space or a sign, at a capital
/// after a small letter, or at the first letter.
fn word_start(before: Option<char>, now: char) -> bool {
    match before {
        None => true,
        Some(b) => !b.is_alphanumeric() || (b.is_lowercase() && now.is_uppercase()),
    }
}

/// Where the query is in the text in one piece, big or small letters alike:
/// the byte range.
fn find(query: &str, text: &str) -> Option<Range<usize>> {
    for (start, _) in text.char_indices() {
        let mut rest = text[start..].char_indices();
        let mut end = start;
        let whole = query.chars().all(|q| match rest.next() {
            Some((at, t)) if same(q, t) => {
                end = start + at + t.len_utf8();
                true
            }
            _ => false,
        });
        if whole {
            return Some(start..end);
        }
    }
    None
}

/// How well `query` matches `text`: None unless every letter of the query
/// is in the text, in order. Higher is better:
/// - the query in one piece beats scattered letters;
/// - at the start of the text beats the start of a word, which beats the
///   middle of one;
/// - scattered letters score more when they follow each other or start words;
/// - a shorter text wins a tie, as it is closer to what was typed.
pub fn score(query: &str, text: &str) -> Option<i32> {
    let query = query.trim();
    if query.is_empty() {
        return Some(0);
    }
    let length = text.chars().count().min(400) as i32;
    if let Some(found) = find(query, text) {
        let before = text[..found.start].chars().next_back();
        let first = text[found.start..].chars().next().unwrap_or(' ');
        let place = if found.start == 0 {
            300
        } else if word_start(before, first) {
            200
        } else {
            0
        };
        let offset = text[..found.start].chars().count().min(100) as i32;
        return Some(1000 + place - offset - length / 4);
    }
    let mut wanted = query.chars().filter(|c| !c.is_whitespace()).peekable();
    let (mut total, mut last, mut before) = (0, None::<usize>, None);
    for (at, letter) in text.chars().enumerate() {
        let Some(&want) = wanted.peek() else {
            break;
        };
        if same(want, letter) {
            total += 10;
            if last.is_some_and(|l| l + 1 == at) {
                total += 15;
            }
            if word_start(before, letter) {
                total += 25;
            }
            let gap = last.map_or(at, |l| at - l - 1).min(10);
            total -= gap as i32;
            last = Some(at);
            wanted.next();
        }
        before = Some(letter);
    }
    if wanted.peek().is_some() {
        return None;
    }
    Some(total - length / 4)
}

/// An issue number typed, with or without `#`, against an item's number:
/// the same number first, then numbers that start with it.
pub(crate) fn number_score(query: &str, number: Option<u64>) -> Option<i32> {
    let digits = query.trim().trim_start_matches('#');
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let want: u64 = digits.parse().ok()?;
    let mut have = number?;
    if have == want {
        return Some(2000);
    }
    while have > want {
        have /= 10;
    }
    (have == want && want > 0).then_some(1500)
}

/// What a task that needs the user gets on top of its score: enough to win
/// over a match about as good (the start of the text against the start of a
/// word), never over a clearly better one (in one piece against scattered,
/// or its exact number).
const NEEDS_YOU: i32 = 150;

/// The score of one item: its title, or its number.
fn rank(query: &str, item: &Item) -> Option<i32> {
    let best = match (score(query, &item.title), number_score(query, item.number)) {
        (Some(a), Some(b)) => a.max(b),
        (a, b) => a.or(b)?,
    };
    Some(best + item.boost)
}

/// The byte ranges of `text` that the query matched, to light them up.
pub fn marks(query: &str, text: &str) -> Vec<Range<usize>> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    if let Some(found) = find(query, text) {
        return vec![found];
    }
    let mut wanted = query.chars().filter(|c| !c.is_whitespace()).peekable();
    let mut out: Vec<Range<usize>> = Vec::new();
    for (at, letter) in text.char_indices() {
        let Some(&want) = wanted.peek() else {
            break;
        };
        if same(want, letter) {
            let end = at + letter.len_utf8();
            match out.last_mut() {
                Some(run) if run.end == at => run.end = end,
                _ => out.push(at..end),
            }
            wanted.next();
        }
    }
    if wanted.peek().is_some() {
        return Vec::new();
    }
    out
}

// ---------------------------------------------------------------- what needs you

/// Is the card drawn in a "Your call" column? The rule of `stage::counts`,
/// where every card count on the board and the red badge come from, so
/// Ctrl+J stops at exactly the cards those numbers count.
fn your_call(project: &Project, card: &Card) -> bool {
    card.repo < project.repos.len()
        && !card.is_archived()
        && project
            .column_for(card)
            .is_some_and(|column| column.kind == Kind::NeedsYou)
}

/// Everything that needs the user, in a fixed order: project by project as
/// in the list, and in each one the longest wait first (the wait as the
/// away digest dates it). That is the cards in "Your call", and the open
/// questions of the orchestrator and team leads.
pub fn waiting(projects: &[Project]) -> Vec<Go> {
    let mut all = Vec::new();
    for project in projects {
        let mut here: Vec<(u64, Go)> = Vec::new();
        for card in project.cards.iter().filter(|c| your_call(project, c)) {
            let state = status::of_card(project, card);
            let since = digest::action(project, card, &state).map_or(card.updated, |(_, at)| at);
            here.push((since, Go::Card(project.key, card.id)));
        }
        let bosses = project
            .agents
            .iter()
            .filter(|a| !matches!(a.role, Role::Worker { .. }));
        for agent in bosses {
            if let Some((entry, _)) = question::pending(agent) {
                here.push((entry.at, Go::Question(project.key, agent.id)));
            }
        }
        digest::longest_wait_first(&mut here, |(since, _)| *since);
        all.extend(here.into_iter().map(|(_, go)| go));
    }
    all
}

/// The place in `all` Ctrl+J goes to: the one after where it went last; the
/// first of the open project when it has not gone anywhere yet, or when that
/// one no longer needs the user.
pub fn next(all: &[Go], last: Option<Go>, current: Option<u64>) -> Option<usize> {
    if all.is_empty() {
        return None;
    }
    if let Some(at) = last.and_then(|last| all.iter().position(|go| *go == last)) {
        return Some((at + 1) % all.len());
    }
    let here = all
        .iter()
        .position(|go| current.is_some() && go.project() == current);
    Some(here.unwrap_or(0))
}

// ---------------------------------------------------------------- the list

/// "1 needs you", "3 need you".
fn need_words(count: usize) -> String {
    if count == 1 {
        "1 needs you".to_owned()
    } else {
        format!("{count} need you")
    }
}

/// Every result, in the order an empty search shows them: what needs the
/// user, the actions, the projects, the team, the settings pages, then the
/// tasks of the open project and then of the others.
pub fn items(app: &App) -> Vec<Item> {
    let mut out = Vec::new();
    let current = app.project();
    let waiting = waiting(&app.state.projects).len();
    if waiting > 0 {
        out.push(Item {
            go: Go::Do(Act::Next),
            icon: Icon::Alert,
            tint: RED,
            title: "Go to the next thing that needs you".to_owned(),
            detail: need_words(waiting),
            tool: None,
            hint: "Go there",
            number: None,
            key: Some("J"),
            boost: 0,
        });
    }
    // The open project's tasks, with their state: what needs the user first,
    // then the stuck ones that can be tried again. The state is read once.
    let (mut live, mut over) = (Vec::new(), Vec::new());
    let mut retry = Vec::new();
    let mut asks = Vec::new();
    if let Some(project) = current {
        for card in &project.cards {
            let mut item = card_item(project, card, None);
            if your_call(project, card) {
                let state = status::of_card(project, card);
                let what = digest::action(project, card, &state)
                    .map_or(Kind::NeedsYou.hint(), |(what, _)| what);
                item.icon = Icon::Alert;
                item.tint = RED;
                item.boost = NEEDS_YOU;
                item.detail = format!("{} \u{b7} {what}", Kind::NeedsYou.title());
                asks.push(item);
                continue;
            }
            if card.is_over() {
                over.push(item);
                continue;
            }
            if !app.is_demo()
                && let Some(state) = retry_state(project, card)
            {
                retry.push(Item {
                    go: Go::Retry(project.key, card.worker),
                    icon: Icon::Refresh,
                    tint: ORANGE,
                    title: format!("Retry: {}", card.title),
                    detail: state.text(crate::resume::local_offset()),
                    tool: None,
                    hint: "Try again",
                    number: item.number,
                    key: None,
                    boost: 0,
                });
            }
            live.push(item);
        }
    }
    out.extend(asks);
    out.extend(retry);
    actions(app, &mut out);
    for project in &app.state.projects {
        let repos: Vec<&str> = project.repos.iter().map(|r| r.name.as_str()).collect();
        out.push(Item {
            go: Go::Project(project.key),
            icon: Icon::Folder,
            tint: VIOLET,
            title: project.name.clone(),
            detail: repos.join(", "),
            tool: None,
            hint: "Open project",
            number: None,
            key: None,
            boost: 0,
        });
    }
    for project in &app.state.projects {
        let here = current.is_some_and(|c| c.key == project.key);
        for agent in &project.agents {
            let (tint, hint) = match agent.role {
                Role::Chief => (VIOLET, "Open"),
                Role::Lead { .. } => (GREEN, "Open"),
                Role::Worker { .. } => (crate::style::BLUE, "Open chat"),
            };
            let model = words::model(&agent.spec);
            out.push(Item {
                go: Go::Agent(project.key, agent.id),
                icon: Icon::Cpu,
                tint,
                title: words::agent(&agent.name),
                detail: if here {
                    model
                } else {
                    format!("{model} \u{b7} {}", project.name)
                },
                tool: Some(agent.spec.provider),
                hint,
                number: None,
                key: None,
                boost: 0,
            });
        }
    }
    if current.is_some() {
        for (at, page) in crate::ui::SETTINGS_PAGES.iter().enumerate() {
            out.push(Item {
                go: Go::Page(at),
                icon: page.icon,
                tint: MUTED,
                title: format!("Settings: {}", page.name),
                detail: page.about.to_owned(),
                tool: None,
                hint: "Open in settings",
                number: None,
                key: None,
                boost: 0,
            });
        }
    }
    // Live tasks before the ones that are over.
    out.extend(live);
    out.extend(over);
    // The archived threads of closed cards, found by the card's title.
    if let Some(project) = current
        && let Some(chief) = project.chief()
        && !app.state.old_chat
    {
        for line in crate::ui::threads::archived(project, chief, crate::model::Thread::General) {
            let crate::model::Thread::Card(id) = line.thread else {
                continue;
            };
            out.push(Item {
                go: Go::Thread(project.key, id),
                icon: Icon::Chat,
                tint: MUTED,
                title: line.title,
                detail: words::ARCHIVED_THREAD.to_owned(),
                tool: None,
                hint: words::OPEN_THREAD,
                number: None,
                key: None,
                boost: 0,
            });
        }
    }
    for project in &app.state.projects {
        if current.is_some_and(|c| c.key == project.key) {
            continue;
        }
        for card in &project.cards {
            out.push(card_item(project, card, Some(&project.name)));
        }
    }
    // Each setting by its own name, last: an empty search shows the tasks
    // first, and a search finds the setting and opens its page.
    if current.is_some() {
        for (at, name) in crate::ui::SETTINGS_ROWS {
            let page = &crate::ui::SETTINGS_PAGES[at];
            out.push(Item {
                go: Go::Page(at),
                icon: page.icon,
                tint: MUTED,
                title: name.to_owned(),
                detail: format!("Settings: {}", page.name),
                tool: None,
                hint: "Open in settings",
                number: None,
                key: None,
                boost: 0,
            });
        }
    }
    out
}

fn retry_state(project: &Project, card: &Card) -> Option<status::State> {
    if card.is_over() || project.agent(card.worker)?.busy {
        return None;
    }
    let state = status::of_card(project, card);
    state.is_problem().then_some(state)
}

/// A task as a result. `elsewhere` names its project when it is not the
/// open one.
fn card_item(project: &Project, card: &crate::model::Card, elsewhere: Option<&str>) -> Item {
    let number = card.issue.or(card.pr.as_ref().map(|pr| pr.number));
    let mut detail = number.map(|n| format!("#{n}")).unwrap_or_default();
    let mut add = |part: &str| {
        if !part.is_empty() {
            if !detail.is_empty() {
                detail.push_str(" \u{b7} ");
            }
            detail.push_str(part);
        }
    };
    add(project.repos.get(card.repo).map_or("", |r| r.name.as_str()));
    add(elsewhere.unwrap_or_default());
    let (icon, tint) = if card.merged {
        (Icon::Merge, MUTED)
    } else if card.is_over() {
        (Icon::CheckCircle, MUTED)
    } else {
        (Icon::Branch, crate::style::BLUE)
    };
    Item {
        go: Go::Card(project.key, card.id),
        icon,
        tint,
        title: card.title.clone(),
        detail,
        tool: None,
        hint: "Open task",
        number,
        key: None,
        boost: 0,
    }
}

/// The actions that make sense now, with words for what they will do.
fn actions(app: &App, out: &mut Vec<Item>) {
    let has_project = app.project().is_some();
    let mut add = |act, icon, title: &str, key, hint| {
        out.push(Item {
            go: Go::Do(act),
            icon,
            tint: TEXT_2,
            title: title.to_owned(),
            detail: String::new(),
            tool: None,
            hint,
            number: None,
            key,
            boost: 0,
        });
    };
    if !app.is_demo() {
        add(
            Act::NewProject,
            Icon::Plus,
            "New project",
            Some("N"),
            "Start",
        );
    }
    if has_project {
        let state = &app.state;
        add(
            Act::Settings,
            Icon::Settings,
            "Open settings",
            Some(","),
            "Open",
        );
        add(
            Act::Boards,
            Icon::Grid,
            "Show the boards",
            Some("1"),
            "Show",
        );
        add(
            Act::Plan,
            Icon::Eye,
            "Show the plan and issues",
            Some("2"),
            "Show",
        );
        let map = state.show_map;
        let chat = state.chat_open && !app.is_rail(Side::Right);
        let list = state.sidebar_open && !app.is_rail(Side::Left);
        let flip = |on: bool, what: &str| format!("{} {what}", if on { "Hide" } else { "Show" });
        add(Act::Map, Icon::Map, &flip(map, "the map"), None, "Switch");
        // Fit uses measurements taken while laying out the boards.
        if app.settings.is_none() && app.form.is_none() && app.page == crate::Page::Board {
            add(
                Act::Fit,
                Icon::Fit,
                "Fit all boards in the window",
                None,
                "Fit",
            );
        }
        add(
            Act::Chat,
            Icon::PanelRight,
            &flip(chat, "the chat"),
            None,
            "Switch",
        );
        add(
            Act::Sidebar,
            Icon::PanelLeft,
            &flip(list, "the project list"),
            None,
            "Switch",
        );
    }
    if !app.is_demo() {
        add(
            Act::Refresh,
            Icon::Refresh,
            "Refresh: read GitHub again",
            None,
            "Refresh",
        );
    }
    add(
        Act::Keys,
        Icon::Search,
        "Keyboard shortcuts",
        Some("/"),
        "Show",
    );
}

// ---------------------------------------------------------------- doing it

/// The messages that do what a result says, in order. A result in another
/// project opens that project first; one on the board leaves the settings
/// or the new-project form first.
pub fn messages(app: &App, go: Go) -> Vec<Message> {
    let mut out = Vec::new();
    if app.popup.is_some() || app.agent_popup.is_some() {
        out.push(Message::ClosePopup);
    }
    let enter = |key: u64, out: &mut Vec<Message>| -> bool {
        let Some(index) = app.state.projects.iter().position(|p| p.key == key) else {
            return false;
        };
        if app.state.current != Some(index) {
            out.push(Message::SelectProject(index));
        } else {
            if app.settings.is_some() {
                out.push(Message::CloseSettings);
            }
            if app.form.is_some() {
                out.push(Message::FormCancel);
            }
        }
        true
    };
    match go {
        Go::Project(key) => {
            enter(key, &mut out);
        }
        Go::Card(key, card) => {
            if enter(key, &mut out) {
                out.push(Message::OpenCard(card));
            }
        }
        Go::Agent(key, id) => {
            if enter(key, &mut out) {
                let agent = app
                    .state
                    .projects
                    .iter()
                    .find(|p| p.key == key)
                    .and_then(|p| p.agent(id));
                if agent.is_some_and(|a| matches!(a.role, Role::Worker { .. })) {
                    out.push(Message::SelectAgent(id));
                } else {
                    out.push(Message::OpenAgent(id));
                }
            }
        }
        Go::Question(key, id) => {
            if let Some(index) = app.state.projects.iter().position(|p| p.key == key) {
                out.push(Message::OpenQuestion(index, id));
            }
        }
        Go::Retry(key, id) => {
            if enter(key, &mut out) {
                out.push(Message::Retry(id));
            }
        }
        Go::Thread(key, id) => {
            let chief = app
                .state
                .projects
                .iter()
                .find(|p| p.key == key)
                .and_then(|p| p.chief())
                .map(|a| a.id);
            if let Some(chief) = chief
                && enter(key, &mut out)
            {
                out.push(Message::SelectAgent(chief));
                out.push(Message::OpenThread(crate::model::Thread::Card(id)));
            }
        }
        Go::Page(page) => {
            if app.settings.is_none() {
                out.push(Message::OpenSettings);
            }
            out.push(Message::SettingsPage(page));
        }
        Go::Do(act) => {
            if matches!(act, Act::Map | Act::Chat | Act::Sidebar)
                && let Some(project) = app.project()
            {
                enter(project.key, &mut out);
                if act == Act::Map && app.page != crate::Page::Board {
                    out.push(Message::ShowPage(crate::Page::Board));
                }
            }
            out.push(match act {
                Act::Next => Message::Shortcut(Shortcut::Next),
                Act::NewProject => Message::Shortcut(Shortcut::NewProject),
                Act::Settings => Message::OpenSettings,
                Act::Boards => Message::Shortcut(Shortcut::Boards),
                Act::Plan => Message::Shortcut(Shortcut::Plan),
                Act::Map => Message::ToggleMap,
                Act::Fit => Message::FitBoard,
                Act::Refresh => Message::RefreshAll,
                Act::Chat if app.state.chat_open && app.is_rail(Side::Right) => {
                    Message::Peek(Side::Right)
                }
                Act::Sidebar if app.state.sidebar_open && app.is_rail(Side::Left) => {
                    Message::Peek(Side::Left)
                }
                Act::Chat => Message::TogglePane(Side::Right),
                Act::Sidebar => Message::TogglePane(Side::Left),
                Act::Keys => Message::Help,
            });
        }
    }
    out
}

impl App {
    pub(crate) fn refresh_palette(&mut self) {
        if self
            .palette
            .rows()
            .any(|(_, item)| !item.go.available(self))
        {
            self.palette.items = items(self);
            self.palette.filter();
        }
    }

    /// Ctrl+K: opens the palette over whatever is on screen, or closes it.
    pub(crate) fn toggle_palette(&mut self) -> Task<Message> {
        if self.palette.open {
            self.palette.close();
            return Task::none();
        }
        let mut tasks = Vec::new();
        if self.popup.is_some() || self.agent_popup.is_some() {
            tasks.push(self.update(Message::ClosePopup));
        }
        let items = items(self);
        self.palette.show(items);
        tasks.push(iced::widget::operation::focus(ID));
        Task::batch(tasks)
    }

    pub(crate) fn palette_update(&mut self, msg: Msg) -> Task<Message> {
        if !self.palette.open {
            return Task::none();
        }
        match msg {
            Msg::Query(query) => self.palette.search(query),
            Msg::Move(by) => self.palette.step(by),
            Msg::Pick(at) => self.palette.pick(at),
            Msg::Close => self.palette.close(),
            Msg::Run(clicked) => {
                let Some(go) = clicked.or_else(|| self.palette.chosen(None)) else {
                    return Task::none();
                };
                if !go.available(self) {
                    return Task::none();
                }
                self.palette.close();
                return self.go(go);
            }
        }
        Task::none()
    }

    /// Ctrl+J: the next thing that needs the user, cycling through them all.
    pub(crate) fn next_needing(&mut self) -> Task<Message> {
        self.palette.close();
        let all = waiting(&self.state.projects);
        let current = self.project().map(|p| p.key);
        let Some(at) = next(&all, self.palette.jumped, current) else {
            self.notice = Some("Nothing needs you right now.".to_owned());
            return Task::none();
        };
        self.palette.jumped = Some(all[at]);
        self.go(all[at])
    }

    fn go(&mut self, go: Go) -> Task<Message> {
        let steps = messages(self, go);
        Task::batch(steps.into_iter().map(|step| self.update(step)))
    }
}

/// While the palette is open, Up and Down move through the results; the
/// search box leaves those keys alone.
pub fn keys() -> iced::Subscription<Message> {
    use iced::keyboard::{Event, Key, key::Named};
    iced::event::listen_with(|event, _, _| match event {
        iced::Event::Keyboard(Event::KeyPressed {
            key: Key::Named(named),
            modifiers,
            ..
        }) if modifiers.is_empty() => match named {
            Named::ArrowUp => Some(Message::Palette(Msg::Move(-1))),
            Named::ArrowDown => Some(Message::Palette(Msg::Move(1))),
            _ => None,
        },
        _ => None,
    })
}

// ---------------------------------------------------------------- drawing

/// A key as it is printed on the keyboard.
pub(crate) fn keycap<'a>(label: impl text::IntoFragment<'a>) -> Element<'a, Message> {
    container(text(label).size(text_size::CAPTION).color(TEXT_2))
        .padding([sp::S2, sp::S6])
        .style(panel(CARD, LINE, radius::SM))
        .into()
}

/// The search box without a box: the sheet is the box.
fn bare(theme: &Theme, status: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: Background::Color(Color::TRANSPARENT),
        border: Border::default(),
        ..input(theme, status)
    }
}

/// The title with the matched letters lit up.
pub(crate) fn title<'a>(query: &str, words: &'a str) -> Element<'a, Message> {
    let mut spans: Vec<Span<'a, (), Font>> = Vec::new();
    let mut at = 0;
    for found in marks(query, words) {
        if found.start > at {
            spans.push(span(&words[at..found.start]).color(TEXT));
        }
        spans.push(span(&words[found.clone()]).color(VIOLET).font(semibold()));
        at = found.end;
    }
    if at < words.len() {
        spans.push(span(&words[at..]).color(TEXT));
    }
    rich_text(spans)
        .size(text_size::BODY)
        .wrapping(Wrapping::None)
        .into()
}

fn result<'a>(palette: &'a Palette, at: usize, item: &'a Item) -> Element<'a, Message> {
    let picked = at == palette.picked;
    let mark = container(icon(item.icon, icon_size::MD, item.tint))
        .center_x(sp::S28)
        .center_y(sp::S28)
        .style(wash(item.tint, alpha::TINT, radius::SM));
    let detail = text(&item.detail)
        .size(text_size::CAPTION)
        .color(MUTED)
        .wrapping(Wrapping::None);
    // An agent's model comes with its tool's mark, as on cards and chats.
    let detail: Element<'a, Message> = match item.tool {
        Some(tool) => row![provider_mark(tool, text_size::CAPTION * mark::CHIP), detail]
            .spacing(sp::S6)
            .align_y(Center)
            .into(),
        None => detail.into(),
    };
    let words = row![title(&palette.query, &item.title), detail]
        .spacing(sp::S10)
        .align_y(Center);
    // The picked row says what Enter does; the others show their own key.
    let end: Element<'a, Message> = if picked {
        row![
            text(item.hint).size(text_size::CAPTION).color(TEXT_2),
            keycap("Enter"),
        ]
        .spacing(sp::S8)
        .align_y(Center)
        .into()
    } else if let Some(key) = item.key {
        keycap(format!("{}+{key}", modifier()))
    } else {
        text(item.hint)
            .size(text_size::CAPTION)
            .color(MUTED)
            .wrapping(Wrapping::None)
            .into()
    };
    let body = row![mark, container(words).width(Fill).clip(true), end]
        .spacing(sp::S12)
        .align_y(Center);
    mouse_area(
        button(body)
            .width(Fill)
            .padding([sp::S8, sp::S12])
            .style(nav(picked))
            .on_press(Message::Palette(Msg::Run(Some(item.go)))),
    )
    .on_enter(Message::Palette(Msg::Pick(at)))
    .into()
}

fn hline<'a>() -> Element<'a, Message> {
    rule::horizontal(sp::HAIR).style(line).into()
}

/// The palette over a dimmed screen. A click outside it closes it.
pub fn view(app: &App) -> Element<'_, Message> {
    let palette = &app.palette;
    let field = text_input("Find a project, task, agent or action", &palette.query)
        .id(ID)
        .on_input(|query| Message::Palette(Msg::Query(query)))
        .on_submit(Message::Palette(Msg::Run(None)))
        .size(text_size::SUBHEAD)
        .padding([sp::S16, 0.0])
        .style(bare);
    let head = row![icon(Icon::Search, icon_size::LG, MUTED), field]
        .spacing(sp::S12)
        .align_y(Center)
        .padding([0.0, sp::S20]);
    let mut list = Column::new().spacing(sp::S2);
    for (at, item) in palette.rows() {
        list = list.push(result(palette, at, item));
    }
    if palette.count() == 0 {
        list = list.push(
            container(
                text("Nothing matches. Try fewer letters, or a task's number.")
                    .size(text_size::BODY)
                    .color(MUTED),
            )
            .padding([sp::S16, sp::S12]),
        );
    }
    let count = match palette.count() {
        1 => "1 result".to_owned(),
        n => format!("{n} results"),
    };
    let foot = row![
        keycap("Up"),
        keycap("Down"),
        text("to move").size(text_size::CAPTION).color(MUTED),
        space::horizontal().width(sp::S8),
        keycap("Enter"),
        text("to open").size(text_size::CAPTION).color(MUTED),
        space::horizontal().width(sp::S8),
        keycap("Esc"),
        text("to close").size(text_size::CAPTION).color(MUTED),
        space::horizontal(),
        text(count).size(text_size::CAPTION).color(MUTED),
    ]
    .spacing(sp::S6)
    .align_y(Center)
    .padding([sp::S10, sp::S20]);
    let card = container(column![
        head,
        hline(),
        container(list).padding(sp::S8),
        hline(),
        foot
    ])
    .width(WIDTH)
    .style(sheet(VIOLET));
    let shade = crate::style::shade(1.0);
    let layer = container(opaque(card))
        .width(Fill)
        .height(Fill)
        .align_x(Center)
        .padding(Padding {
            top: TOP,
            ..Padding::ZERO
        })
        .style(panel(shade, shade, 0.0));
    opaque(mouse_area(layer).on_press(Message::Palette(Msg::Close)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(title: &str, number: Option<u64>) -> Item {
        Item {
            go: Go::Do(Act::Keys),
            icon: Icon::Grid,
            tint: MUTED,
            title: title.to_owned(),
            detail: String::new(),
            tool: None,
            hint: "Open",
            number,
            key: None,
            boost: 0,
        }
    }

    fn titles(palette: &Palette) -> Vec<&str> {
        palette
            .hits
            .iter()
            .map(|(_, at)| palette.items[*at].title.as_str())
            .collect()
    }

    #[test]
    fn letters_must_come_in_order() {
        assert!(score("gift", "Choose the gift card amounts").is_some());
        assert!(score("GIFT", "Choose the gift card amounts").is_some());
        assert!(score("gca", "Choose the gift card amounts").is_some());
        assert!(score("tfig", "Choose the gift card amounts").is_none());
        assert!(score("giftx", "Choose the gift card amounts").is_none());
        assert_eq!(score("", "anything"), Some(0));
        assert_eq!(score("  ", "anything"), Some(0));
    }

    #[test]
    fn one_piece_beats_scattered_and_a_start_beats_a_middle() {
        let whole = score("card", "Send the gift card by email").unwrap();
        let scattered = score("card", "Create a raw draft").unwrap();
        assert!(whole > scattered, "{whole} vs {scattered}");
        let start = score("set", "Settings: App").unwrap();
        let word = score("set", "Quick set up").unwrap();
        let middle = score("set", "Unsettled work").unwrap();
        assert!(start > word && word > middle, "{start} {word} {middle}");
        // Scattered letters at the starts of words beat scattered ones inside.
        let starts = score("sb", "Show the boards").unwrap();
        let inside = score("sb", "Missing jobs").unwrap();
        assert!(starts > inside, "{starts} vs {inside}");
    }

    #[test]
    fn letters_match_in_any_case_and_script() {
        assert_eq!(score("", ""), Some(0));
        assert_eq!(score("أ", ""), None);
        let mixed = "🧭 أهلاً Gift";
        let matched: String = marks("أهG", mixed)
            .into_iter()
            .map(|range| &mixed[range])
            .collect();
        assert_eq!(matched, "أهG");
        assert!(score("ÉTÉ", "un été chaud").is_some());
        assert!(score("مرحبا", "قل مرحبا للعالم").is_some());
        assert_eq!(marks("gift", "The Gift card"), vec![4..8]);
        assert_eq!(marks("gc", "gift card"), vec![0..1, 5..6]);
        assert!(marks("zz", "gift").is_empty());
    }

    #[test]
    fn a_broad_search_keeps_the_best_fifty_without_growing_the_buffer() {
        let mut palette = Palette::default();
        let mut items = vec![item("A task", None); 5_000];
        items.push(item("Task", None));
        palette.show(items);
        let capacity = palette.hits.capacity();
        assert_eq!(palette.count(), MOST);
        palette.search("task".into());
        assert_eq!(palette.hits.capacity(), capacity);
        assert_eq!(palette.count(), MOST);
        assert_eq!(palette.hits[0].1, 5_000);
        assert_eq!(palette.hits[MOST - 1].1, MOST - 2);
    }

    #[test]
    fn search_ranks_the_best_match_first() {
        let mut palette = Palette::default();
        palette.show(vec![
            item("Settings: Board", None),
            item("Send the gift card by email", Some(108)),
            item("Choose the gift card amounts", Some(107)),
            item("Gift card", Some(12)),
            item("Search orders by name", Some(1070)),
        ]);
        // An empty search keeps the list's own order.
        assert_eq!(palette.count(), 5);
        assert_eq!(titles(&palette)[0], "Settings: Board");
        palette.search("gift".into());
        assert_eq!(
            titles(&palette),
            [
                "Gift card",
                "Send the gift card by email",
                "Choose the gift card amounts"
            ]
        );
        // A number finds the task with that number first, then longer ones.
        palette.search("#107".into());
        assert_eq!(
            titles(&palette),
            ["Choose the gift card amounts", "Search orders by name"]
        );
        palette.search("1070".into());
        assert_eq!(titles(&palette), ["Search orders by name"]);
        palette.search("nothing like it".into());
        assert_eq!(palette.count(), 0);
        assert_eq!(palette.chosen(None), None);
    }

    #[test]
    fn up_and_down_wrap_and_keep_the_pick_on_screen() {
        let mut palette = Palette::default();
        palette.show((0..20).map(|n| item(&format!("Task {n}"), None)).collect());
        assert_eq!((palette.picked, palette.top), (0, 0));
        palette.step(-1);
        assert_eq!(palette.picked, 19);
        assert_eq!(palette.top, 19 + 1 - ROWS);
        palette.step(1);
        assert_eq!((palette.picked, palette.top), (0, 0));
        for _ in 0..ROWS {
            palette.step(1);
        }
        assert_eq!(palette.picked, ROWS);
        assert_eq!(palette.top, 1);
        let shown: Vec<usize> = palette.rows().map(|(at, _)| at).collect();
        assert_eq!(shown.len(), ROWS);
        assert!(shown.contains(&palette.picked));
        // The mouse picks too, and Enter runs what is picked.
        palette.pick(3);
        assert_eq!(palette.picked, 3);
        palette.pick(99);
        assert_eq!(palette.picked, 3);
        assert_eq!(palette.chosen(None), Some(Go::Do(Act::Keys)));
        // A new search starts at the top again.
        palette.search("task 1".into());
        assert_eq!((palette.picked, palette.top), (0, 0));
        assert_eq!(titles(&palette)[0], "Task 1");
        // No results: the keys do nothing.
        palette.search("zzz".into());
        palette.step(1);
        assert_eq!(palette.picked, 0);
        palette.close();
        assert!(!palette.open && palette.count() == 0 && palette.query.is_empty());
    }

    #[test]
    fn next_goes_on_from_the_last_and_wraps() {
        let all = [Go::Card(1, 10), Go::Question(1, 5), Go::Card(2, 3)];
        // First press: the first thing in the open project.
        assert_eq!(next(&all, None, Some(2)), Some(2));
        assert_eq!(next(&all, None, Some(1)), Some(0));
        assert_eq!(next(&all, None, None), Some(0));
        // Then on from there, round and round.
        assert_eq!(next(&all, Some(all[0]), Some(1)), Some(1));
        assert_eq!(next(&all, Some(all[2]), Some(2)), Some(0));
        // The last one was answered: back to the open project's first.
        assert_eq!(next(&all, Some(Go::Card(1, 99)), Some(1)), Some(0));
        assert_eq!(next(&[], None, Some(1)), None);
    }
}
