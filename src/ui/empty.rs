//! Empty places and setup problems. Each one says what is missing or wrong
//! in plain words and offers the one next step as a button, so a new user
//! gets from install to a first task without help and never hits a dead end.

use crate::focus::button;
use iced::widget::button::{Status, Style};
use iced::widget::{Column, Row, column, container, row, text};
use iced::{Center, Color, Fill, Font, Theme};

use super::{El, labeled, z};
use crate::Message;
use crate::icons::{Icon, icon};
use crate::model::{Kind, Project};
use crate::setup::Fix;
use crate::style::{
    BG, INK, LINE, MUTED, PANEL, TEXT, TEXT_2, VIOLET, ghost, icon_size, panel, radius, semibold,
    solid, sp, text_size,
};
use crate::words;

/// A filled violet button for the one main step, a quiet one otherwise.
fn look(main: bool) -> impl Fn(&Theme, Status) -> Style {
    move |theme, status| {
        if main {
            solid(VIOLET)(theme, status)
        } else {
            ghost(true)(theme, status)
        }
    }
}

/// The main button of an empty place: filled violet, icon and words.
fn primary<'a>(which: Icon, label: &'a str, message: Message) -> El<'a> {
    button(labeled(which, label, INK))
        .padding(sp::BUTTON)
        .style(solid(VIOLET))
        .on_press(message)
        .into()
}

/// A starter task as a button. The first is the main one.
fn starter<'a>(task: &'static str, main: bool) -> El<'a> {
    let (which, tint) = if main {
        (Icon::Send, INK)
    } else {
        (Icon::Chat, VIOLET)
    };
    button(
        row![
            icon(which, icon_size::SM, tint),
            text(task).size(text_size::LABEL)
        ]
        .spacing(sp::S10)
        .align_y(Center),
    )
    .width(Fill)
    .padding([sp::S10, sp::S14])
    .style(look(main))
    .on_press(Message::AskChief(task.to_owned()))
    .into()
}

/// The board of a project with no columns yet: a "Start here" card with
/// the starter tasks, or, without repos, the way to add one.
pub fn project<'a>(project: &'a Project) -> El<'a> {
    let card: Column<'a, Message> = if project.repos.is_empty() {
        column![
            row![
                icon(Icon::Folder, icon_size::LG, VIOLET),
                text(words::ADD_REPO)
                    .size(text_size::TITLE)
                    .font(semibold())
            ]
            .spacing(sp::S10)
            .align_y(Center),
            text(words::NO_REPOS).size(text_size::BODY).color(TEXT_2),
            primary(Icon::Plus, words::ADD_REPO, Message::AddRepo),
        ]
    } else {
        let mut starters = Column::new().spacing(sp::S8);
        for (place, task) in words::STARTERS.into_iter().enumerate() {
            starters = starters.push(starter(task, place == 0));
        }
        column![
            row![
                icon(Icon::Play, icon_size::LG, VIOLET),
                text(words::START_HERE)
                    .size(text_size::TITLE)
                    .font(semibold())
            ]
            .spacing(sp::S10)
            .align_y(Center),
            text(words::START_SAYS).size(text_size::BODY).color(TEXT_2),
            starters,
        ]
    };
    let card = container(
        container(card.spacing(sp::BLOCK))
            .padding(sp::SHEET)
            .max_width(crate::style::START_CARD_WIDTH)
            .style(panel(PANEL, LINE, radius::LG)),
    )
    .center_x(Fill)
    .padding(sp::S24);
    container(iced::widget::scrollable(card))
        .center(Fill)
        .into()
}

/// What an empty column on a board says. `first_open` is set on the first
/// open column of a board with no tasks at all, with the repo's name: that
/// column asks for a first task and the others only say what they hold.
/// On a board that has tasks, every empty column offers its own next step.
pub fn lane<'a>(
    meaning: &'a str,
    kind: Kind,
    board_empty: bool,
    first_open: bool,
    repo: Option<&str>,
) -> El<'a> {
    let small = |label: &'a str, message: Message, main: bool| -> El<'a> {
        button(text(label).size(z(text_size::CAPTION)))
            .padding([z(sp::S4), z(sp::S10)])
            .style(look(main))
            .on_press(message)
            .into()
    };
    let says = |line: &'a str| text(line).size(z(text_size::CAPTION)).color(MUTED);
    match (board_empty, first_open) {
        (true, true) => column![
            says(words::NO_TASKS),
            small(
                words::ASK_FIRST,
                Message::AskChief(words::first_task_for(repo)),
                true
            ),
        ],
        (true, false) => column![says(meaning)],
        (false, _) => {
            let (label, prompt) = words::lane_step(kind, repo);
            column![
                says(meaning),
                small(label, Message::AskChief(prompt), false),
            ]
        }
    }
    .spacing(z(sp::S8))
    .into()
}

/// The top of a chat before its first message: what the chat is for, one
/// button that puts a sample message in the box, and that message.
pub fn chat<'a>(is_chief: bool) -> El<'a> {
    let (says, label, sample) = if is_chief {
        (words::CHAT_START, words::ASK_FIRST, words::STARTERS[0])
    } else {
        (words::CHAT_AGENT, words::ASK_STATUS, words::STATUS_PROMPT)
    };
    column![
        icon(Icon::Chat, icon_size::LG, VIOLET),
        text(says).size(text_size::LABEL).color(TEXT_2),
        primary(Icon::Send, label, Message::Suggest(sample.to_owned())),
        text(words::puts(sample))
            .size(text_size::CAPTION)
            .color(MUTED),
    ]
    .spacing(sp::S12)
    .into()
}

/// A command to paste in a terminal, with a Copy button beside it.
fn command<'a>(line: String) -> El<'a> {
    row![
        container(
            text(line.clone())
                .size(text_size::LABEL)
                .font(Font::MONOSPACE)
                .color(TEXT)
        )
        .width(Fill)
        .padding([sp::S6, sp::S10])
        .style(panel(BG, LINE, radius::MD)),
        button(labeled(Icon::Copy, words::COPY_COMMAND, MUTED))
            .padding(sp::BUTTON_SM)
            .style(ghost(true))
            .on_press(Message::Copy(line)),
    ]
    .spacing(sp::S8)
    .align_y(Center)
    .into()
}

/// A failed setup check: what is wrong, what to do, the command to paste
/// if there is one, and the buttons that fix it or check again.
pub fn fix<'a>(fix: Fix, tint: Color, actions: Vec<El<'a>>) -> El<'a> {
    let mut block = column![
        row![
            icon(Icon::Alert, icon_size::SM, tint),
            text(fix.problem).size(text_size::LABEL).color(tint)
        ]
        .spacing(sp::S6)
        .align_y(Center),
        text(fix.step).size(text_size::CAPTION).color(TEXT_2),
    ]
    .spacing(sp::S6);
    if let Some(line) = fix.command {
        block = block.push(command(line));
    }
    if !actions.is_empty() {
        block = block.push(Row::with_children(actions).spacing(sp::S8));
    }
    block.into()
}

/// A small button for a setup fix: the main one is filled.
pub fn fix_button<'a>(which: Icon, label: &'a str, message: Message, main: bool) -> El<'a> {
    button(labeled(which, label, if main { INK } else { MUTED }))
        .padding(sp::BUTTON_SM)
        .style(look(main))
        .on_press(message)
        .into()
}
