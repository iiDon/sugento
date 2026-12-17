//! Everything drawn on screen: the project list, the map with its boards,
//! the chat, the card popup, the settings page and the new-project form.

use crate::focus::button;
use iced::widget::{
    Column, Row, Space, canvas, center, column, container, mouse_area, opaque, row, rule,
    scrollable, space, stack, text, text_input,
};
use iced::{Center, Color, Element, Fill, Length, Padding};

use crate::Left;
use crate::add_repo::RepoLine;
use crate::board::MIN_COLUMN;
use crate::card_design::{self, StepState};
use crate::card_tools::Outcome;
use crate::chatlog;
use crate::icons::{Brand, Icon, brand, icon, logo, provider_color, provider_mark};
use crate::map::Spinner;
use crate::map::{self, Cheer, Flow, Hop, MapView, Mood, Node, Spark, Sparks};
use crate::metrics::{self, Metrics};
use crate::model::{Agent, AgentId, Card, Entry, Kind as Lane, Mode, Project, Role, Who, ago};
use crate::model::{BoardColumn, EFFORTS, ModelSpec, Profile, Provider};
use crate::question::{self, Answer, Question};
use crate::select::{self, Block, Kind, Mark, Painter, Texts};
use crate::setup::{self, RepoCheck, Tool, ToolState};
use crate::status::{self, Attention, State as Status};
use crate::stream::{Row as LiveRow, State as RowState};
use crate::style::{
    BG, BLUE, CARD, GREEN, LANE, LINE, MUTED, ORANGE, PANEL, PINK, RED, SMALL, TEXT, VIOLET, bold,
    card, column_color, ghost, input, line, mix, nav, panel, solid,
};
use crate::style::{
    BROWN, CHOSEN_INK, GREY, LIGHT, ON_CHOSEN, TEAL, alpha, choice, mark, note_box, shade,
    switch_knob, switch_track, well,
};
use crate::style::{
    CARD_HOVER, CLAUDE, CONTROL_H, INK, TASK_LINE, TEXT_2, icon_size, radius, semibold, sheet,
    soft, soft_line, sp, text_size, wash,
};
use crate::table::{self, Align};
use crate::words;
use crate::{App, BOARD, Form, Message, Page, Row as Setting, SHRINK, Saved, Settings, Side};
use iced::advanced::text::highlighter;
use iced::widget::text::Span;
use iced::widget::{rich_text, span};
use std::sync::Arc;

/// The colour that goes with a state.
fn outcome_color(outcome: Outcome) -> Color {
    match outcome {
        Outcome::Success => GREEN,
        Outcome::Cancelled => MUTED,
        Outcome::Failed => ORANGE,
    }
}

fn status_color(state: &Status) -> Color {
    match state {
        Status::NeedsAnswer { .. } | Status::LostToUser => RED,
        Status::Failed(_) | Status::StoppedEarly(_) | Status::Paused { .. } => ORANGE,
        Status::Working { .. } | Status::WaitingForReview | Status::ChecksRunning { .. } => BLUE,
        Status::Ended(outcome) => outcome_color(*outcome),
        Status::WaitingFor { .. }
        | Status::Lost { .. }
        | Status::StoppedByUser
        | Status::Closed => MUTED,
        Status::Done { .. } | Status::Idle => GREEN,
    }
}

/// The local time zone, for clock times.
fn offset() -> i64 {
    crate::resume::local_offset()
}

/// Every pane starts with a bar of this height, so their lines meet.
const BAR: f32 = 64.0;
const GRIP: f32 = crate::layout::GRIP;
const PAD: f32 = sp::S20;
const GAP: f32 = sp::S20;
/// Width of the soft fade at an edge that hides more columns.
const FADE: f32 = sp::S36;
/// Width of the card popup and of an agent's popup, and how tall either
/// may get.
const CARD_POPUP_W: f32 = 580.0;
const AGENT_POPUP_W: f32 = 620.0;
const POPUP_MAX_H: f32 = 720.0;
/// The square with an agent's icon at the top of its popup.
const AVATAR: f32 = 44.0;
/// "All" shows at most this many boards side by side.
pub(crate) const MAX_BOARDS: usize = 3;

type El<'a> = Element<'a, Message>;

/// Gets the text system ready on a thread of its own, from the start of
/// `main` (#538). Otherwise the UI thread pays for it before the first frame,
/// when `boot` makes the first text editor: reading the list of the system's
/// fonts and the fonts the app shows (15–17 ms on Windows). Both threads
/// share one font system, so nothing is done twice; at worst the UI thread
/// waits for what is left.
pub fn warm_fonts() -> Option<std::thread::JoinHandle<()>> {
    use iced::advanced::graphics::text::Paragraph;
    use iced::advanced::text::{self as core_text, Paragraph as _};
    std::thread::Builder::new()
        .name("font-warm".to_owned())
        .spawn(|| {
            for font in [iced::Font::DEFAULT, bold(), iced::Font::MONOSPACE] {
                let _ = Paragraph::with_text(core_text::Text {
                    content: "Sugento 0123 \u{2014} \u{2026} \u{b7}",
                    bounds: iced::Size::INFINITE,
                    size: iced::Pixels(SMALL),
                    line_height: core_text::LineHeight::default(),
                    font,
                    align_x: core_text::Alignment::Default,
                    align_y: iced::alignment::Vertical::Top,
                    shaping: core_text::Shaping::Advanced,
                    wrapping: core_text::Wrapping::None,
                });
            }
        })
        .ok()
}

thread_local! {
    /// How much bigger the boards are drawn than normal.
    static ZOOM: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// A size on a board, made bigger or smaller by the board zoom.
fn z(size: f32) -> f32 {
    size * ZOOM.with(|zoom| zoom.get())
}

pub fn view(app: &App) -> El<'_> {
    ZOOM.with(|zoom| zoom.set(app.state.board_zoom));
    // The side panes slide away when hidden. Outside a project's own page
    // the project list always shows, since its button to bring it back
    // lives on that page.
    let on_board = app.form.is_none() && app.settings.is_none() && app.project().is_some();
    let left = if on_board { app.pane(Side::Left) } else { 1.0 };
    let right = app.pane(Side::Right);
    // In a narrow window a pane folds to a rail, so the board keeps its
    // columns (see `layout`).
    let panes = app.panes();
    let mut layout = Row::new().height(Fill);
    if left > 0.01 {
        layout = match panes.sidebar {
            crate::layout::Pane::Open(width) => layout
                .push(crate::perf::part(
                    "sidebar",
                    container(sidebar(app))
                        .width(width * left)
                        .clip(true)
                        .into(),
                ))
                .push(grip(Side::Left)),
            crate::layout::Pane::Rail => layout.push(
                container(sidebar_rail(app))
                    .width(crate::layout::RAIL * left)
                    .clip(true),
            ),
        };
    }
    layout = match (&app.form, &app.settings, app.project()) {
        (Some(form), _, _) => layout.push(form_view(app, form)),
        (None, Some(settings), Some(project)) => layout.push(settings_view(app, settings, project)),
        (None, _, Some(project)) => {
            layout = layout.push(crate::perf::part(
                "board",
                project_view(app, project).into(),
            ));
            if right > 0.01 {
                layout = match panes.chat {
                    crate::layout::Pane::Open(width) => {
                        layout.push(grip(Side::Right)).push(crate::perf::part(
                            "chat",
                            container(chat(app, project))
                                .width(width * right)
                                .clip(true)
                                .into(),
                        ))
                    }
                    crate::layout::Pane::Rail => layout.push(
                        container(chat_rail(app, project))
                            .width(crate::layout::RAIL * right)
                            .clip(true),
                    ),
                };
            }
            layout
        }
        (None, _, None) => layout.push(welcome(app)),
    };
    let base: El<'_> = container(layout)
        .width(Fill)
        .height(Fill)
        .style(panel(BG, BG, 0.0))
        .into();

    let popup = app.popup().and_then(|(card_id, progress)| {
        let project = app.project()?;
        let item = project.cards.iter().find(|c| c.id == card_id)?;
        let thread_open = project
            .chief()
            .is_some_and(|chief| app.selected == Some(chief.id))
            && app.state.chat_open
            && !app.is_rail(crate::Side::Right)
            && app.open_thread() == crate::model::Thread::Card(card_id);
        Some(card_popup(
            project,
            thread_open,
            item,
            progress,
            app.bar(item),
            app.popup_github.as_deref(),
            &app.popup_talk,
            app.cancel_ask,
            app.remove_ask,
        ))
    });
    let manage = app.agent_popup().and_then(|(id, progress)| {
        let project = app.project()?;
        Some(agent_popup(app, project, project.agent(id)?, progress))
    });
    // Always the same outer shape, with or without a popup on top, so the
    // board keeps its place when a popup opens or closes.
    let top = if app.help {
        Some(crate::shortcuts::view())
    } else if app.palette.open {
        Some(crate::palette::view(app))
    } else {
        popup.or(manage)
    };
    let covered = top.is_some();
    // Under a popup the keyboard stays in the popup: Tab skips the board,
    // and the board's spinners ask for no frames (#526).
    let base = crate::focus::inert(base, covered, app.palette.open);
    let mut layers = iced::widget::Stack::new().push(crate::ambient::hush(base, covered));
    if let Some(top) = top {
        layers = layers.push(top);
    }
    crate::shortcuts::listen(layers.into(), covered)
}

/// The popup of the orchestrator or a team lead: its settings, and what it
/// and the agents under it said to each other.
fn agent_popup<'a>(app: &'a App, project: &'a Project, agent: &'a Agent, progress: f32) -> El<'a> {
    let tint = if agent.role == Role::Chief {
        VIOLET
    } else {
        GREEN
    };
    let (title, about) = match &agent.role {
        Role::Chief => (
            "Orchestrator".to_owned(),
            "Plans the work and manages the team leads.",
        ),
        Role::Lead { repo } => (
            format!(
                "Team lead · {}",
                project
                    .repos
                    .get(*repo)
                    .map(|r| r.name.as_str())
                    .unwrap_or_default()
            ),
            "Turns the plan into issues and runs the workers of this repo.",
        ),
        Role::Worker { .. } => ("Worker".to_owned(), "Does one task."),
    };
    let status = status::of_agent(project, agent);
    let state = pill(status.text(offset()), status_color(&status));
    let head = row![
        container(icon(Icon::Cpu, icon_size::LG, tint))
            .center_x(AVATAR)
            .center_y(AVATAR)
            .style(wash(tint, alpha::TINT, radius::LG)),
        column![
            row![text(title).size(text_size::HEADING).font(bold()), state]
                .spacing(sp::S10)
                .align_y(Center),
            text(about).size(text_size::CAPTION).color(MUTED),
        ]
        .spacing(sp::S4)
        .width(Fill),
        icon_button(Icon::Close, Message::ClosePopup),
    ]
    .spacing(sp::S14)
    .align_y(Center);

    // What can be changed right here.
    let mut controls: Vec<El<'a>> = Vec::new();
    let chief = project.chief_spec.label();
    let picked: Vec<String> = project.worker_specs.iter().map(ModelSpec::label).collect();
    let mut team: Vec<String> = [chief.clone()].into_iter().chain(picked.clone()).collect();
    match &agent.role {
        Role::Chief => {
            controls = vec![
                field(
                    "Orchestrator model and default for team leads",
                    "",
                    model_picker(app, vec![chief.clone()], &team, Message::QuickChief).into(),
                ),
                field(
                    "Worker models",
                    "",
                    model_picker(app, picked.clone(), &team, Message::QuickWorker).into(),
                ),
                setting(
                    "Workers at the same time",
                    "The top limit for the whole project. The orchestrator and team leads are not counted.",
                    stepper(project.max_running.to_string(), Message::Parallel),
                ),
            ];
        }
        Role::Lead { repo } => {
            team.push(agent.spec.label());
            let index = *repo;
            let limit = project.repos.get(index).map_or(0, |r| r.max_workers);
            controls = vec![
                field(
                    "Workers at the same time",
                    "How many workers this team lead may run at once. Auto lets it pick the number for each task.",
                    worker_limit(index, limit),
                ),
                field(
                    "Model for this team lead",
                    "Changes apply on the next turn. Switching to another tool starts a new conversation.",
                    column![
                        segmented(
                            [
                                (
                                    "Same as the orchestrator".to_owned(),
                                    !agent.lead_override,
                                    Message::QuickLead(agent.id, None),
                                ),
                                (
                                    "Own model".to_owned(),
                                    agent.lead_override,
                                    Message::QuickLead(agent.id, Some(agent.spec.label())),
                                ),
                            ],
                            false,
                        ),
                        model_picker(app, vec![agent.spec.label()], &team, |label| {
                            Message::QuickLead(agent.id, Some(label))
                        }),
                    ]
                    .spacing(sp::S8)
                    .into(),
                ),
            ];
        }
        Role::Worker { .. } => {}
    }

    // Everything this agent and the agents next to it told each other,
    // oldest first.
    let mut said: Vec<(u64, String, String, &'a str)> = Vec::new();
    for other in &project.agents {
        let next_to = match (&agent.role, &other.role) {
            (Role::Chief, Role::Lead { .. }) => true,
            (Role::Lead { .. }, Role::Chief) => true,
            (Role::Lead { repo }, Role::Worker { repo: theirs, .. }) => repo == theirs,
            _ => false,
        };
        if !next_to {
            continue;
        }
        for entry in &other.transcript {
            if entry.who == Who::From(agent.name.clone()) {
                said.push((
                    entry.at,
                    agent.name.clone(),
                    other.name.clone(),
                    &entry.text,
                ));
            }
        }
        for entry in &agent.transcript {
            if entry.who == Who::From(other.name.clone()) {
                said.push((
                    entry.at,
                    other.name.clone(),
                    agent.name.clone(),
                    &entry.text,
                ));
            }
        }
    }
    said.sort_by_key(|line| line.0);
    let mut talk = column![section(if agent.role == Role::Chief {
        "TALK WITH THE TEAM LEADS"
    } else {
        "TALK WITH THE ORCHESTRATOR AND WORKERS"
    })]
    .spacing(sp::S8);
    if said.is_empty() {
        talk = talk.push(
            text("Nothing was said yet.")
                .size(text_size::CAPTION)
                .color(MUTED),
        );
    }
    let skip = said.len().saturating_sub(30);
    for (_, from, to, what) in said.into_iter().skip(skip) {
        let mine = from == agent.name;
        let ink = if mine { tint } else { BLUE };
        let cut: String = what.chars().take(700).collect();
        talk = talk.push(
            container(
                column![
                    row![
                        text(words::agent(&from))
                            .size(text_size::CAPTION)
                            .font(bold())
                            .color(ink),
                        icon(Icon::ChevronRight, icon_size::XS, MUTED),
                        text(words::agent(&to))
                            .size(text_size::CAPTION)
                            .color(MUTED),
                    ]
                    .spacing(sp::S6)
                    .align_y(Center),
                    rich(&cut),
                ]
                .spacing(sp::S6),
            )
            .width(Fill)
            .padding(sp::S12)
            .style(wash(ink, alpha::WASH, radius::MD)),
        );
    }

    let mut actions = row![
        button(labeled(Icon::Chat, "Chat with it", INK))
            .padding(sp::BUTTON)
            .style(solid(VIOLET))
            .on_press(Message::ClosePopup)
    ]
    .spacing(sp::S10)
    .align_y(Center);
    // Only a live session can end the turn and stay open.
    if agent.busy && project.live_session && app.has_live_turn(agent.id) {
        actions = actions.push(
            button(labeled(Icon::Stop, "Interrupt", MUTED))
                .padding(sp::BUTTON)
                .style(ghost(true))
                .on_press(Message::Interrupt(agent.id)),
        );
    }
    if agent.busy {
        actions = actions.push(
            button(labeled(Icon::Stop, "Stop", RED))
                .padding(sp::BUTTON)
                .style(ghost(true))
                .on_press(Message::Stop(agent.id)),
        );
    }

    let sheet = container(
        column![
            head,
            scrollable(
                Column::new()
                    .push((!controls.is_empty()).then(|| lined(controls, 0.0)))
                    .push(talk)
                    .spacing(sp::S24)
                    .padding(Padding {
                        right: sp::S12,
                        ..Padding::ZERO
                    })
            )
            .height(Fill),
            hline(),
            actions
        ]
        .spacing(sp::S16),
    )
    .width(AGENT_POPUP_W)
    .max_height(POPUP_MAX_H)
    .padding(sp::SHEET)
    .style(sheet(tint));
    let rise = Padding {
        top: (1.0 - progress) * 56.0,
        ..Padding::ZERO
    };
    let shade = shade(progress);
    opaque(
        mouse_area(
            center(container(opaque(sheet)).padding(rise).center_y(Fill))
                .style(panel(shade, shade, 0.0)),
        )
        .on_press(Message::ClosePopup),
    )
}

// ---------------------------------------------------------------- pieces

fn hline<'a>() -> El<'a> {
    rule::horizontal(sp::HAIR).style(line).into()
}

/// Says that a newer version is out, with one button to switch to it.
fn update_card<'a>(app: &'a App, release: &'a crate::update::Release) -> El<'a> {
    let mut list = column![
        row![
            dot(GREEN),
            text("Update available")
                .size(text_size::LABEL)
                .font(bold())
                .width(Fill),
        ]
        .spacing(sp::S8)
        .align_y(Center)
    ]
    .spacing(sp::S8);
    list = list.push(
        text(format!(
            "Version {} is out. You have {}.",
            release.version,
            crate::update::CURRENT
        ))
        .size(SMALL)
        .color(MUTED),
    );
    if let Some(error) = &app.update_error {
        list = list.push(text(error).size(SMALL).color(ORANGE));
    }
    if release.zip.is_empty() {
        // No ready download for this system: show where to get it.
        list = list.push(
            text(crate::update::PAGE)
                .size(SMALL)
                .color(MUTED)
                .wrapping(text::Wrapping::Glyph),
        );
    } else {
        let label = if app.updating {
            "Updating…"
        } else {
            "Update and restart"
        };
        list = list.push(
            button(
                text(label)
                    .size(text_size::LABEL)
                    .font(bold())
                    .width(Fill)
                    .align_x(Center),
            )
            .width(Fill)
            .padding(sp::BUTTON)
            .style(solid(VIOLET))
            .on_press_maybe((!app.updating).then_some(Message::UpdateNow)),
        );
    }
    container(list)
        .width(Fill)
        .padding(sp::S12)
        .style(panel(
            GREEN.scale_alpha(alpha::WASH),
            GREEN.scale_alpha(alpha::EDGE),
            radius::LG,
        ))
        .into()
}

/// The folded usage line: each tool with its fullest meter. A tool with no
/// meters (not read yet, or failed) shows only its name, never "0%".
fn folded_usage(usage: &[crate::usage::ToolUsage]) -> String {
    let parts: Vec<String> = usage
        .iter()
        .map(
            |u| match u.meters.iter().map(|m| m.percent).reduce(f32::max) {
                Some(top) => format!("{} {}%", u.tool, top.clamp(0.0, 100.0).round()),
                None => u.tool.to_owned(),
            },
        )
        .collect();
    parts.join(" · ")
}

/// How full each subscription is: one bar per limit, and when it resets.
fn usage_card<'a>(app: &'a App, folded: bool) -> El<'a> {
    if folded {
        // One line: the fullest meter of each tool, cut with an ellipsis
        // (never silently clipped) when the sidebar is narrow.
        let all = folded_usage(&app.usage);
        // Room beside the clock, the "PLAN USAGE" label and the padding.
        let room = (((app.pane_width(Side::Left) - 190.0) / 6.0) as usize).max(6);
        let line = row![
            icon(Icon::Clock, icon_size::XS, MUTED),
            text("PLAN USAGE").size(SMALL).font(bold()).color(MUTED),
            space::horizontal(),
            text(cut_cells(&all, room).into_owned())
                .size(SMALL)
                .color(MUTED)
                .wrapping(text::Wrapping::None),
        ]
        .spacing(sp::S8)
        .align_y(Center);
        return container(line)
            .width(Fill)
            .padding(sp::BUTTON)
            .clip(true)
            .style(well)
            .into();
    }
    let mut list = column![
        row![
            icon(Icon::Clock, icon_size::XS, MUTED),
            text("PLAN USAGE").size(SMALL).font(bold()).color(MUTED)
        ]
        .spacing(sp::S6)
        .align_y(Center)
    ]
    .spacing(sp::S8);
    let now = crate::model::now();
    for usage in &app.usage {
        let tint = if usage.tool == "Claude" { CLAUDE } else { TEXT };
        let mut head = row![
            dot(tint),
            text(usage.tool)
                .size(text_size::CAPTION)
                .font(bold())
                .width(Fill)
        ]
        .spacing(sp::S8)
        .align_y(Center);
        if !usage.plan.is_empty() {
            head = head.push(text(&usage.plan).size(SMALL).color(MUTED));
        }
        list = list.push(head);
        if let Some(note) = &usage.note {
            list = list.push(text(note).size(SMALL).color(ORANGE));
        }
        for meter in &usage.meters {
            let full = meter.percent.clamp(0.0, 100.0);
            let ink = if full >= 90.0 {
                RED
            } else if full >= 70.0 {
                ORANGE
            } else {
                GREEN
            };
            let lit = (full.round() as u16).max(1);
            let bar = row![
                container(Space::new().height(sp::S4))
                    .width(Length::FillPortion(lit))
                    .style(panel(ink, ink, radius::ROUND)),
                container(Space::new().height(sp::S4))
                    .width(Length::FillPortion((100 - lit.min(100)).max(1)))
                    .style(panel(LINE, LINE, radius::ROUND)),
            ]
            .spacing(sp::S2);
            // "2h 10m", "3d 4h" or "12m" until the limit is empty again.
            let left = meter.resets.map(|at| {
                let minutes = at.saturating_sub(now) / 60;
                match minutes {
                    0..=59 => format!("{minutes}m"),
                    60..=1439 => format!("{}h {}m", minutes / 60, minutes % 60),
                    _ => format!("{}d {}h", minutes / 1440, minutes % 1440 / 60),
                }
            });
            list = list.push(
                column![
                    row![
                        text(&meter.label).size(SMALL).color(TEXT_2),
                        space::horizontal(),
                        text(left.map_or_else(String::new, |left| format!("resets in {left}")))
                            .size(SMALL)
                            .color(MUTED),
                        space::horizontal(),
                        text(format!("{}%", full.round()))
                            .size(SMALL)
                            .font(bold())
                            .color(ink),
                    ]
                    .spacing(sp::S4),
                    bar,
                ]
                .spacing(sp::S4),
            );
        }
    }
    container(list)
        .width(Fill)
        .padding(sp::S12)
        .style(well)
        .into()
}

/// The border of a side pane. Drag it to make the pane wider or narrower.
fn grip<'a>(side: Side) -> El<'a> {
    mouse_area(
        container(rule::vertical(sp::HAIR).style(line))
            .width(GRIP)
            .height(Fill)
            .center_x(GRIP),
    )
    .on_press(Message::Grab(side))
    .interaction(iced::mouse::Interaction::ResizingHorizontally)
    .into()
}

/// The side of a square button on a rail.
const RAIL_BUTTON: f32 = 40.0;

/// The project list folded to a rail in a narrow window: the logo, which
/// opens the whole list, a tile for each project (with a red dot when it
/// needs you) and the settings.
fn sidebar_rail(app: &App) -> El<'_> {
    let open = tip_at(
        button(center(logo(icon_size::XL)))
            .width(RAIL_BUTTON)
            .height(RAIL_BUTTON)
            .padding(0)
            .style(ghost(false))
            .on_press(Message::Peek(Side::Left)),
        words::SHOW_PROJECTS,
        iced::widget::tooltip::Position::Right,
    );
    let mut tiles = Column::new().spacing(sp::S6).align_x(Center);
    for (index, project) in app.state.projects.iter().enumerate() {
        let active = app.form.is_none() && app.state.current == Some(index);
        let (waiting, _) = sidebar_counts(project, None);
        let tint = if active { CHOSEN_INK } else { MUTED };
        let letter: String = project
            .name
            .chars()
            .next()
            .map(|c| c.to_uppercase().collect())
            .unwrap_or_default();
        let tile = container(text(letter).size(text_size::BODY).font(bold()).color(tint))
            .center_x(Fill)
            .center_y(Fill);
        let face: El<'_> = if waiting > 0 {
            stack![
                tile,
                container(dot(RED))
                    .width(Fill)
                    .align_x(iced::alignment::Horizontal::Right)
                    .padding(sp::S4),
            ]
            .into()
        } else {
            tile.into()
        };
        let name = if waiting > 0 {
            words::needs_you(&project.name, waiting)
        } else {
            project.name.clone()
        };
        tiles = tiles.push(tip_at(
            button(face)
                .width(RAIL_BUTTON)
                .height(RAIL_BUTTON)
                .padding(0)
                .style(nav(active))
                .on_press(Message::SelectProject(index)),
            name,
            iced::widget::tooltip::Position::Right,
        ));
    }
    let settings = tip_at(
        button(center(icon(Icon::Settings, icon_size::MD, MUTED)))
            .width(RAIL_BUTTON)
            .height(RAIL_BUTTON)
            .padding(0)
            .style(nav(app.settings.is_some()))
            .on_press(Message::OpenSettings),
        words::with_keys(
            words::SETTINGS,
            &crate::shortcuts::keys(crate::shortcuts::Shortcut::Settings),
        ),
        iced::widget::tooltip::Position::Right,
    );
    let content = column![
        container(open).center_x(Fill).center_y(BAR),
        hline(),
        scrollable(container(tiles).center_x(Fill).padding([sp::S10, 0.0])).height(Fill),
        hline(),
        container(settings).center_x(Fill).padding(sp::S10),
    ];
    row![
        container(content)
            .width(Fill)
            .height(Fill)
            .style(panel(PANEL, PANEL, 0.0)),
        vline(),
    ]
    .into()
}

/// The chat folded to a rail in a narrow window: one button opens it.
fn chat_rail<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    // Who the chat is with, so the rail says where a click goes.
    let with = app
        .selected
        .and_then(|id| project.agent(id))
        .map(|agent| match agent.role {
            Role::Chief => "Orchestrator".to_owned(),
            _ => words::agent(&agent.name),
        });
    let hint = match with {
        Some(with) => format!("{}: {with}", words::SHOW_CHAT),
        None => words::SHOW_CHAT.to_owned(),
    };
    let open = tip_at(
        button(center(icon(Icon::Chat, icon_size::MD, TEXT)))
            .width(RAIL_BUTTON)
            .height(RAIL_BUTTON)
            .padding(0)
            .style(ghost(false))
            .on_press(Message::Peek(Side::Right)),
        hint,
        iced::widget::tooltip::Position::Left,
    );
    row![
        vline(),
        container(column![
            container(open).center_x(Fill).center_y(BAR),
            hline()
        ])
        .width(Fill)
        .height(Fill)
        .style(panel(PANEL, PANEL, 0.0)),
    ]
    .into()
}

fn vline<'a>() -> El<'a> {
    rule::vertical(sp::HAIR).style(line).into()
}

fn dot<'a>(color: Color) -> El<'a> {
    container(Space::new().width(sp::S8).height(sp::S8))
        .style(panel(color, color, radius::ROUND))
        .into()
}

/// Shows a small label under a control while the pointer rests on it.
fn tip<'a>(control: impl Into<El<'a>>, label: impl text::IntoFragment<'a>) -> El<'a> {
    tip_at(control, label, iced::widget::tooltip::Position::Bottom)
}

/// Like `tip`, on the given side of the control.
fn tip_at<'a>(
    control: impl Into<El<'a>>,
    label: impl text::IntoFragment<'a>,
    side: iced::widget::tooltip::Position,
) -> El<'a> {
    tooltip_at(control, label, side).into()
}

fn tooltip<'a>(
    control: impl Into<El<'a>>,
    label: impl text::IntoFragment<'a>,
) -> iced::widget::Tooltip<'a, Message> {
    tooltip_at(control, label, iced::widget::tooltip::Position::Bottom)
}

fn tooltip_at<'a>(
    control: impl Into<El<'a>>,
    label: impl text::IntoFragment<'a>,
    side: iced::widget::tooltip::Position,
) -> iced::widget::Tooltip<'a, Message> {
    iced::widget::tooltip(
        control,
        container(text(label).size(text_size::CAPTION).color(TEXT))
            .padding(sp::BUTTON_SM)
            .style(panel(CARD, LINE, radius::MD)),
        side,
    )
    .gap(sp::S6)
}

/// A square button that shows only an icon.
fn icon_button<'a>(which: Icon, message: Message) -> El<'a> {
    button(center(icon(which, icon_size::MD, MUTED)))
        .width(CONTROL_H)
        .height(CONTROL_H)
        .padding(0)
        .style(ghost(true))
        .on_press(message)
        .into()
}

/// What the refresh button says: busy, or how the last look went.
pub(crate) fn refresh_words(app: &App) -> String {
    if app.checking {
        "Checking for updates…".to_owned()
    } else if app.check_failed {
        "Could not reach GitHub".to_owned()
    } else if let Some(release) = &app.update {
        format!("Update {} is ready", release.version)
    } else if app.checked {
        "You have the latest version".to_owned()
    } else {
        "Check GitHub and look for updates".to_owned()
    }
}

/// A header button: the icon alone when the bar is tight, else with a short
/// name. Its hover text is kept either way. It lights up under the mouse,
/// darkens while pressed and is tinted while its thing is `on`; `busy` puts
/// a spinner in place of the icon.
fn header_button<'a>(
    app: &App,
    which: Icon,
    label: &'static str,
    state: (bool, bool),
    compact: bool,
    message: Message,
    hint: impl text::IntoFragment<'a>,
) -> El<'a> {
    // Whether its thing is on, and whether it is busy (a spinner shows).
    let (on, busy) = state;
    let tint = if on { CHOSEN_INK } else { MUTED };
    let glyph = |size: f32| -> El<'a> {
        if busy {
            spinner(app, VIOLET)
        } else {
            icon(which, size, tint)
        }
    };
    let face = if compact {
        button(center(glyph(icon_size::MD))).width(CONTROL_H)
    } else {
        button(
            container(
                row![glyph(icon_size::MD), text(label).size(text_size::LABEL)]
                    .spacing(sp::S8)
                    .align_y(Center),
            )
            .center_y(Fill)
            .padding([0.0, sp::S8]),
        )
    };
    tip(
        face.height(CONTROL_H)
            .padding(0)
            .style(nav(on))
            .on_press(message),
        hint,
    )
}

/// A button with an icon and a label.
fn labeled<'a>(which: Icon, label: &'a str, tint: Color) -> Row<'a, Message> {
    row![
        icon(which, icon_size::MD, tint),
        text(label).size(text_size::LABEL)
    ]
    .spacing(sp::S8)
    .align_y(Center)
}

/// A small rounded tag, such as a status.
fn pill<'a>(label: String, color: Color) -> El<'a> {
    container(text(label).size(SMALL).font(semibold()).color(color))
        .padding(sp::CHIP)
        .style(wash(color, alpha::TINT, radius::ROUND))
        .into()
}

/// The top bar of a pane.
fn bar<'a>(content: impl Into<El<'a>>) -> El<'a> {
    container(content)
        .height(BAR)
        .width(Fill)
        .padding([0.0, PAD])
        .align_y(Center)
        .into()
}

// --------------------------------------------------------------- sidebar

/// The two badges of a project, or of one of its repos: the cards in "Your
/// call" (red, the same number as that column on the board) and the open
/// tasks (grey).
pub(crate) fn sidebar_counts(project: &Project, repo: Option<usize>) -> (usize, usize) {
    let repos: Vec<usize> = match repo {
        Some(repo) => vec![repo],
        None => (0..project.repos.len()).collect(),
    };
    let open = project
        .cards
        .iter()
        .filter(|c| repos.contains(&c.repo) && !c.is_over())
        .count();
    (crate::stage::your_call(project, &repos), open)
}

/// The red badge: how many cards wait in "Your call", by its name on the
/// board.
fn your_call_pill<'a>(project: &Project, cards: usize) -> El<'a> {
    let column = project
        .columns
        .iter()
        .filter(|c| c.kind == Lane::NeedsYou && project.shows(c))
        .map(|c| c.name.as_str())
        .collect::<Vec<_>>()
        .join(" + ");
    let words = if cards == 1 {
        format!("1 card in {column}")
    } else {
        format!("{cards} cards in {column}")
    };
    tip(pill(cards.to_string(), RED), words)
}

/// The projects, and the repos of the open one.
fn project_list(app: &App) -> El<'_> {
    let mut list = column![
        row![
            section("PROJECTS"),
            space::horizontal(),
            text(app.state.projects.len().to_string())
                .size(SMALL)
                .color(MUTED)
        ]
        .padding([0.0, sp::S6])
    ]
    .spacing(sp::S6);
    for (index, project) in app.state.projects.iter().enumerate() {
        let active = app.form.is_none() && app.state.current == Some(index);
        let (waiting, tasks) = sidebar_counts(project, None);
        // A project with several repos opens up to show them. Clicking the
        // project shows all boards; clicking a repo shows only that one.
        let many = project.repos.len() > 1;
        let whole = active && (app.focus.is_none() || !many);
        // A small tile with the first letter, like an app icon.
        let tint = if active { CHOSEN_INK } else { MUTED };
        let letter: String = project
            .name
            .chars()
            .next()
            .map(|c| c.to_uppercase().collect())
            .unwrap_or_default();
        let tile = container(text(letter).size(text_size::BODY).font(bold()).color(tint))
            .center_x(30)
            .center_y(30)
            .style(panel(
                crate::style::project_tile(active),
                tint.scale_alpha(alpha::STRONG),
                radius::MD,
            ));
        let repos = project.repos.len();
        let sub = format!(
            "{repos} {} · {tasks} {}",
            if repos == 1 { "repo" } else { "repos" },
            if tasks == 1 { "task" } else { "tasks" }
        );
        let mut item = row![
            tile,
            column![
                fitted_line(
                    project.name.clone(),
                    text_size::BODY,
                    bold(),
                    if whole { TEXT } else { MUTED }
                ),
                fitted_line(sub, SMALL, iced::Font::DEFAULT, MUTED),
            ]
            .spacing(sp::S2)
            .width(Fill),
        ]
        .spacing(sp::S6)
        .align_y(Center);
        if waiting > 0 {
            item = item.push(your_call_pill(project, waiting));
        }
        if many {
            let arrow = if active && app.tree_open {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            // Only the arrow folds the list; the row itself just opens
            // the project.
            item = if active {
                item.push(
                    button(icon(arrow, icon_size::SM, TEXT))
                        .padding(sp::S4)
                        .style(nav(false))
                        .on_press(Message::ToggleTree),
                )
            } else {
                item.push(icon(arrow, icon_size::SM, MUTED))
            };
        }
        let head = button(item)
            .width(Fill)
            .padding(sp::S6)
            .style(nav(whole))
            .on_press(Message::SelectProject(index));
        // Leads and the orchestrator have no cards. Keep their questions
        // reachable even when the project is closed or the map is hidden.
        let mut head = column![head].spacing(sp::S2);
        for agent in &project.agents {
            if matches!(agent.role, Role::Worker { .. }) || question::pending(agent).is_none() {
                continue;
            }
            let reply = format!("Reply to {}", words::agent(&agent.name));
            head = head.push(
                button(
                    row![
                        icon(Icon::Chat, icon_size::SM, ORANGE),
                        text(reply).size(text_size::CAPTION).color(ORANGE),
                    ]
                    .spacing(sp::S6)
                    .align_y(Center),
                )
                .width(Fill)
                .padding(sp::BUTTON_SM)
                .style(ghost(false))
                .on_press(Message::OpenQuestion(index, agent.id)),
            );
        }
        let unfolded = app.tree * app.tree * (3.0 - 2.0 * app.tree);
        if !(active && many) || unfolded < 0.01 {
            list = list.push(head);
            continue;
        }
        // The repos hang on a thin line under the project, like a tree.
        const REPO_ROW: f32 = CONTROL_H + sp::S2;
        let mut branches = Column::new().spacing(sp::S2);
        for (place, repo) in project.repos.iter().enumerate() {
            let picked = app.focus == Some(place);
            let (asks, open) = sidebar_counts(project, Some(place));
            // The dot says what the repo's team lead is doing.
            let state = project
                .lead_of(place)
                .map_or(MUTED, |lead| status_color(&status::of_agent(project, lead)));
            let mut line = row![
                // A short twig from the tree line to the row.
                container(rule::horizontal(sp::HAIR).style(line)).width(sp::S10),
                container(dot(state))
                    .center_x(sp::S16)
                    .center_y(sp::S16)
                    .style(panel(
                        state.scale_alpha(alpha::TINT),
                        state.scale_alpha(alpha::STRONG),
                        radius::MD
                    )),
                fitted_line(
                    repo.name.clone(),
                    text_size::LABEL,
                    if picked { bold() } else { iced::Font::DEFAULT },
                    if picked { TEXT } else { MUTED }
                )
            ]
            .spacing(sp::S8)
            .align_y(Center);
            if asks > 0 {
                line = line.push(your_call_pill(project, asks));
            }
            let tasks = if open == 1 {
                "1 open task".to_owned()
            } else {
                format!("{open} open tasks")
            };
            line = line.push(tip(
                container(text(open.to_string()).size(SMALL).color(MUTED))
                    .padding(sp::CHIP)
                    .style(panel(CARD, LINE, radius::MD)),
                tasks,
            ));
            branches = branches.push(
                button(line)
                    .width(Fill)
                    .height(CONTROL_H)
                    .padding(Padding {
                        top: sp::S6,
                        bottom: sp::S6,
                        left: 0.0,
                        right: sp::S10,
                    })
                    .style(nav(picked))
                    .on_press(Message::SelectRepo(index, place)),
            );
        }
        let tree = row![
            container(rule::vertical(sp::HAIR).style(line))
                .width(sp::HAIR)
                .height(Length::Fixed(
                    project.repos.len() as f32 * REPO_ROW - sp::S6
                )),
            branches
        ]
        .spacing(0.0)
        .height(Length::Shrink)
        .padding(Padding {
            left: sp::S20,
            right: sp::S6,
            ..Padding::ZERO
        });
        // The list of repos slides open and shut.
        let full = project.repos.len() as f32 * REPO_ROW;
        let tree = container(tree)
            .height(Length::Fixed(full * unfolded))
            .clip(true);
        list = list.push(
            container(column![head, tree].spacing(sp::S4))
                .padding(Padding {
                    bottom: sp::S6,
                    ..Padding::ZERO
                })
                .style(well),
        );
    }
    list = list.push(
        button(
            container(labeled(Icon::Plus, "New project", MUTED))
                .width(Fill)
                .center_x(Fill),
        )
        .width(Fill)
        .padding([sp::S10, sp::S10])
        .style(ghost(true))
        .on_press(Message::NewProject),
    );

    list.into()
}

/// What sits under the project list: update, usage, demo and notices.
fn sidebar_cards(app: &App, fold_usage: bool) -> Column<'_, Message> {
    let mut foot = Column::new().spacing(sp::S10);
    if let Some(release) = &app.update {
        foot = foot.push(update_card(app, release));
    }
    if !app.usage.is_empty() {
        foot = foot.push(usage_card(app, fold_usage));
    }
    if app.is_demo() {
        foot = foot.push(
            container(
                column![
                    row![
                        dot(VIOLET),
                        text("Demo").size(text_size::LABEL).font(bold()),
                    ]
                    .spacing(sp::S8)
                    .align_y(Center),
                    text("Sample data. Nothing runs and nothing is saved.")
                        .size(text_size::CAPTION)
                        .color(MUTED),
                    button(
                        container(labeled(Icon::Back, "Exit demo", INK))
                            .width(Fill)
                            .center_x(Fill)
                    )
                    .width(Fill)
                    .padding([sp::S8, sp::S10])
                    .style(solid(VIOLET))
                    .on_press(Message::ExitDemo),
                ]
                .spacing(sp::S10),
            )
            .padding(sp::S12)
            .style(panel(
                VIOLET.scale_alpha(alpha::WASH),
                VIOLET.scale_alpha(alpha::EDGE),
                radius::LG,
            )),
        );
    }
    for (folder, ask) in &app.mcp_asks {
        foot = foot.push(mcp_card(app, folder, ask));
    }
    for (folder, ask) in &app.claude_asks {
        let name = folder_name(folder);
        let title = if ask.commands {
            format!(
                "{name}: approve shell commands, env variables, permission rules and `.claude` files?"
            )
        } else {
            format!("{name}: approve `.claude` skills, commands and agents?")
        };
        let approve = Message::ApproveClaude(folder.clone(), ask.approvals.clone());
        foot = foot.push(ask_card(app, title, &ask.hash, &ask.lines, approve));
    }
    if let Some(notice) = &app.lock_notice {
        foot = foot.push(
            container(
                column![
                    text(notice).size(text_size::CAPTION).color(ORANGE),
                    button(text("Dismiss").size(text_size::CAPTION))
                        .padding(sp::BUTTON_SM)
                        .on_press(Message::DismissLockNotice),
                ]
                .spacing(sp::S6),
            )
            .width(Fill)
            .padding([sp::S8, sp::S10])
            .style(panel(
                ORANGE.scale_alpha(alpha::WASH),
                ORANGE.scale_alpha(alpha::EDGE),
                radius::MD,
            )),
        );
    }
    if let Some(notice) = &app.notice {
        foot = foot.push(
            container(text(notice).size(text_size::CAPTION).color(ORANGE))
                .width(Fill)
                .padding([sp::S8, sp::S10])
                .style(panel(
                    ORANGE.scale_alpha(alpha::WASH),
                    ORANGE.scale_alpha(alpha::EDGE),
                    radius::MD,
                )),
        );
    }
    foot
}

/// How many lines of a `.mcp.json` show before the user asks for the rest.
const MCP_LINES: usize = 8;

/// A repo's `.mcp.json` waiting for a yes.
fn mcp_card<'a>(
    app: &App,
    folder: &'a std::path::Path,
    ask: &'a crate::mcp::project::Ask,
) -> El<'a> {
    let title = format!("{}: approve `.mcp.json`?", folder_name(folder));
    let approve = Message::ApproveMcp(folder.to_path_buf(), ask.hash.clone());
    ask_card(app, title, &ask.hash, &ask.lines, approve)
}

fn folder_name(folder: &std::path::Path) -> String {
    let name = folder.file_name().unwrap_or(folder.as_os_str());
    name.to_string_lossy().into_owned()
}

/// A box with lines to read and an Approve button that stays in reach below
/// them and works only once all of them can be read. `hash` tells which
/// lines the user asked to see in full.
fn ask_card<'a>(
    app: &App,
    title: String,
    hash: &str,
    lines: &'a [String],
    approve: Message,
) -> El<'a> {
    let all = lines.len() <= MCP_LINES || app.mcp_shown.contains(hash);
    let shown = if all { lines.len() } else { MCP_LINES };
    let mut column = Column::new().spacing(sp::S2);
    for line in &lines[..shown] {
        column = column.push(
            text(line)
                .size(text_size::CAPTION)
                .color(MUTED)
                .wrapping(text::Wrapping::Glyph),
        );
    }
    // Room for the scrollbar, which lies over the right edge.
    let scroll = scrollable(column.padding(Padding {
        right: sp::S14,
        ..Padding::ZERO
    }));
    let scroll = container(scroll).max_height(220);
    let mut body = column![text(title).size(text_size::LABEL).font(bold()), scroll].spacing(sp::S8);
    if !all {
        let more = format!("Show {} more lines", lines.len() - shown);
        body = body.push(
            button(text(more).size(text_size::CAPTION))
                .padding([sp::S6, sp::S10])
                .on_press(Message::ShowMcp(hash.to_owned())),
        );
    }
    body = body.push(
        button(
            text("Approve")
                .size(text_size::CAPTION)
                .color(if all { INK } else { MUTED }),
        )
        .padding([sp::S6, sp::S10])
        .style(solid(VIOLET))
        .on_press_maybe(all.then_some(approve)),
    );
    container(body)
        .width(Fill)
        .padding(sp::S12)
        .style(panel(
            VIOLET.scale_alpha(alpha::WASH),
            VIOLET.scale_alpha(alpha::EDGE),
            radius::LG,
        ))
        .into()
}

/// The least height the project list keeps when cards are pinned under it.
const MIN_LIST: f32 = 220.0;

/// Spare pixels asked for on top of `MIN_LIST` to cover wrong card guesses.
const ESTIMATE_MARGIN: f32 = 40.0;

/// How the sidebar spends its height.
#[derive(Debug, PartialEq, Clone, Copy)]
enum SideLayout {
    /// List scrolls on top, cards pinned below.
    Pinned,
    /// Same, but the usage card is one line.
    PinnedFolded,
    /// No room to pin: list and cards scroll as one.
    Scroll,
}

/// Picks the layout from the free height and the height of the cards.
/// The list keeps `MIN_LIST`; the cards give way first. The card heights are
/// guesses, so `ESTIMATE_MARGIN` extra room is asked for before pinning: a
/// card that renders a little taller than its guess still leaves the list its
/// minimum, and when in doubt the whole sidebar scrolls instead.
fn side_layout(height: f32, cards: f32, cards_folded: f32) -> SideLayout {
    let need = MIN_LIST + ESTIMATE_MARGIN;
    if height - cards >= need {
        SideLayout::Pinned
    } else if height - cards_folded >= need {
        SideLayout::PinnedFolded
    } else {
        SideLayout::Scroll
    }
}

// Card heights in pixels. They are guesses made by eye and rounded UP: a
// too-big guess only folds the usage card a little early. A guess that is
// too small is absorbed by `ESTIMATE_MARGIN` in `side_layout`. The test
// `the_list_keeps_its_minimum_for_every_mix_of_cards` checks only the
// arithmetic on these numbers, not how tall a card really renders.
const CARD_GAP: f32 = sp::S10;
const UPDATE_CARD: f32 = 120.0;
const DEMO_CARD: f32 = 130.0;
const NOTICE_CARD: f32 = 50.0;
const MCP_CARD_BASE: f32 = 110.0;
const MCP_LINE: f32 = 16.0;
const USAGE_FOLDED: f32 = 34.0;
const USAGE_HEAD: f32 = 34.0;
const USAGE_TOOL: f32 = 30.0;
const USAGE_METER: f32 = 36.0;
const USAGE_NOTE: f32 = 16.0;

/// What sits under the list, as plain numbers (so the sizes can be tested).
#[derive(Default, Clone)]
struct CardsIn {
    update: bool,
    demo: bool,
    notice: bool,
    lock_notice: bool,
    /// Lines of each `.mcp.json` waiting for a yes.
    mcp: Vec<usize>,
    /// Per tool: its number of meters, and whether it has a note.
    usage: Vec<(usize, bool)>,
}

/// A rough height of the cards under the list, whole and with usage folded.
fn cards_estimate(c: &CardsIn) -> (f32, f32) {
    let mut both = 0.0;
    let mut add = |h: f32| both += h + CARD_GAP;
    if c.update {
        add(UPDATE_CARD);
    }
    if c.demo {
        add(DEMO_CARD);
    }
    for lines in &c.mcp {
        add(MCP_CARD_BASE + MCP_LINE * (*lines).min(MCP_LINES) as f32);
    }
    if c.notice {
        add(NOTICE_CARD);
    }
    if c.lock_notice {
        add(NOTICE_CARD);
    }
    if c.usage.is_empty() {
        return (both, both);
    }
    let tools: f32 = c
        .usage
        .iter()
        .map(|(meters, note)| {
            USAGE_TOOL + USAGE_METER * *meters as f32 + if *note { USAGE_NOTE } else { 0.0 }
        })
        .sum();
    (
        both + USAGE_HEAD + tools + CARD_GAP,
        both + USAGE_FOLDED + CARD_GAP,
    )
}

fn cards_height(app: &App) -> (f32, f32) {
    cards_estimate(&CardsIn {
        update: app.update.is_some(),
        demo: app.is_demo(),
        notice: app.notice.is_some(),
        lock_notice: app.lock_notice.is_some(),
        mcp: app
            .mcp_asks
            .values()
            .map(|a| a.lines.len())
            .chain(app.claude_asks.values().map(|a| a.lines.len()))
            .collect(),
        usage: app
            .usage
            .iter()
            .map(|u| (u.meters.len(), u.note.is_some()))
            .collect(),
    })
}

fn sidebar(app: &App) -> El<'_> {
    let brand = row![
        logo(icon_size::XL),
        text("Sugento").size(text_size::SUBHEAD).font(bold())
    ]
    .spacing(sp::S10)
    .align_y(Center);
    // The list always keeps a usable height. The cards shrink to a line
    // first, and only a very short window scrolls everything as one.
    let middle = iced::widget::responsive(move |size| {
        let list = project_list(app);
        let (whole, folded) = cards_height(app);
        match side_layout(size.height, whole, folded) {
            SideLayout::Pinned | SideLayout::PinnedFolded => {
                let fold = side_layout(size.height, whole, folded) == SideLayout::PinnedFolded;
                column![
                    scrollable(container(list).padding(Padding {
                        right: sp::S6,
                        ..Padding::ZERO
                    }))
                    .direction(scrollable::Direction::Vertical(
                        scrollable::Scrollbar::new()
                            .width(sp::S4)
                            .scroller_width(sp::S4),
                    ))
                    .height(Fill),
                    sidebar_cards(app, fold)
                ]
                .spacing(sp::S12)
                .into()
            }
            SideLayout::Scroll => {
                scrollable(column![list, sidebar_cards(app, true)].spacing(sp::S12))
                    .direction(scrollable::Direction::Vertical(
                        scrollable::Scrollbar::new()
                            .width(sp::S4)
                            .scroller_width(sp::S4),
                    ))
                    .spacing(sp::S2)
                    .height(Fill)
                    .into()
            }
        }
    });
    let mut body = column![middle].spacing(sp::S10).padding(sp::S10);
    // Settings stays in sight at every height.
    if app.project().is_some() {
        body = body.push(hline()).push(
            button(labeled(Icon::Settings, "Settings", MUTED))
                .width(Fill)
                .padding([sp::S10, sp::S10])
                .style(nav(app.settings.is_some()))
                .on_press(Message::OpenSettings),
        );
    }
    container(column![bar(brand), hline(), body])
        .width(app.pane_width(Side::Left))
        .height(Fill)
        .style(panel(PANEL, PANEL, 0.0))
        .into()
}

fn welcome(app: &App) -> El<'_> {
    let ready = setup::ready(&app.tools);
    let checking = app.tools.iter().any(|t| t.state == ToolState::Checking);
    let status = Row::with_children(app.tools.iter().map(|tool| {
        let tint = match &tool.state {
            ToolState::Ready(_) => GREEN,
            ToolState::Checking => MUTED,
            ToolState::SignedOut => ORANGE,
            ToolState::Missing if tool.required => RED,
            ToolState::Missing => crate::style::EDGE,
        };
        container(
            row![
                dot(tint),
                text(tool.name).size(text_size::CAPTION).color(MUTED)
            ]
            .spacing(sp::S8)
            .align_y(Center),
        )
        .padding(sp::BUTTON_SM)
        .style(panel(PANEL, LINE, radius::XL))
        .into()
    }))
    .spacing(sp::S8);
    let verdict = if checking {
        text("Checking your tools…")
            .size(text_size::CAPTION)
            .color(MUTED)
    } else if ready {
        text("Your tools are ready.")
            .size(text_size::CAPTION)
            .color(GREEN)
    } else {
        text("Some tools need a fix. The setup shows you how.")
            .size(text_size::CAPTION)
            .color(ORANGE)
    };
    let content = column![
        logo(icon_size::HERO),
        text("One chat. A whole team of agents.")
            .size(text_size::DISPLAY)
            .font(bold()),
        text("You talk to one orchestrator. It plans the work, keeps it on GitHub as issues, and runs a team lead per repo with workers that open the pull requests.")
            .size(text_size::BODY)
            .color(MUTED),
        row![
            button(labeled(Icon::Plus, "Set up my first project", INK))
                .padding([sp::S12, sp::S20])
                .style(solid(VIOLET))
                .on_press(Message::NewProject),
            button(labeled(Icon::Play, "Watch the demo", MUTED))
                .padding([sp::S12, sp::S20])
                .style(ghost(true))
                .on_press(Message::StartDemo),
        ]
        .spacing(sp::S10),
        column![status, verdict].spacing(sp::S10),
    ]
    .spacing(sp::S20)
    .max_width(560);
    container(content).center(Fill).into()
}

// ----------------------------------------------------------- map + boards

/// The repos whose boards are on screen right now.
fn shown_repos(app: &App, project: &Project) -> Vec<usize> {
    match app.focus {
        Some(repo) if repo < project.repos.len() => vec![repo],
        _ => (0..project.repos.len().min(MAX_BOARDS)).collect(),
    }
}

/// The width of a board with all its columns open at their narrowest.
fn min_board(columns: usize) -> f32 {
    // One line between columns and two pixels for the frame.
    columns.max(1) as f32 * (MIN_COLUMN + 1.0) + 1.0
}

/// How many text cells a character takes: wide characters (CJK, Hangul,
/// full-width forms, emoji) take two, joiners and marks take none.
fn cells(c: char) -> usize {
    match c as u32 {
        0x200D | 0xFE00..=0xFE0F | 0x1F3FB..=0x1F3FF => 0,
        // Combining marks: Latin, Hebrew, Arabic, Thai and symbol marks.
        0x0300..=0x036F
        | 0x0591..=0x05C7
        | 0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED
        | 0x0E31
        | 0x0E34..=0x0E3A
        | 0x0E47..=0x0E4E
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x20D0..=0x20FF
        | 0xFE20..=0xFE2F => 0,
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1FAFF
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// `title` cut to at most `max` cells, ending in an ellipsis if cut. Never
/// cuts inside a joined emoji, or between a letter and its marks, for the
/// scripts listed in `cells` (Latin, Hebrew, Arabic, Thai). Marks of other
/// scripts count as a cell each, so such names may be cut a little short.
fn cut_cells(title: &str, max: usize) -> std::borrow::Cow<'_, str> {
    // Groups: a base character plus what joins onto it.
    let mut groups: Vec<(usize, usize)> = Vec::new(); // (start byte, cells)
    let mut joined = false;
    for (at, c) in title.char_indices() {
        let w = cells(c);
        if (w == 0 || joined) && !groups.is_empty() {
            let last = groups.last_mut().unwrap();
            last.1 = last.1.max(w);
        } else {
            groups.push((at, w));
        }
        joined = c == '\u{200D}';
    }
    let total: usize = groups.iter().map(|g| g.1).sum();
    if total <= max {
        return title.into();
    }
    let mut used = 0;
    let mut end = 0;
    for (index, &(_, w)) in groups.iter().enumerate() {
        if used + w + 1 > max {
            break;
        }
        used += w;
        end = groups.get(index + 1).map_or(title.len(), |g| g.0);
    }
    format!("{}\u{2026}", title[..end].trim_end()).into()
}

/// `title` cut to at most `max` characters, ending in an ellipsis if cut.
pub(crate) fn cut_title(title: &str, max: usize) -> std::borrow::Cow<'_, str> {
    if title.chars().count() <= max {
        return title.into();
    }
    let kept: String = title.chars().take(max.saturating_sub(1)).collect();
    format!("{}\u{2026}", kept.trim_end()).into()
}

/// The number in a column's header: its cards, from `stage::counts`, as in
/// the summary row. "Your call" turns red while it holds a card.
fn lane_count<'a>(column: &BoardColumn, cards: usize, plain: Color) -> El<'a> {
    let asks = column.kind == Lane::NeedsYou && cards > 0;
    text(cards.to_string())
        .size(z(text_size::CAPTION))
        .font(bold())
        .color(if asks { RED } else { plain })
        .wrapping(text::Wrapping::None)
        .into()
}

/// How far to move a fade strip so it sits on the edge of the view. A strip
/// lies on one edge of the board; if that edge is in view there is nothing
/// hidden there, and the strip moves far out of sight.
fn fade_shift(strip: iced::Rectangle, view: iced::Rectangle, left: bool) -> iced::Vector {
    let shift = if left {
        (strip.x < view.x - 0.5).then(|| view.x - strip.x)
    } else {
        let (edge, end) = (strip.x + strip.width, view.x + view.width);
        (edge > end + 0.5).then(|| end - edge)
    };
    match shift {
        Some(x) => iced::Vector::new(x, 0.0),
        None => iced::Vector::new(0.0, 1.0e7),
    }
}

/// The board's scroll view, which only reports a real scroll: a column
/// that grows or closes changes its width on every frame (#366).
fn quiet_board<'a>(app: &App, boards: impl Into<El<'a>>) -> El<'a> {
    crate::quiet::only(boards, app.board_offset(), |message| match message {
        Message::BoardScrolled(at) => Some(*at),
        _ => None,
    })
}

/// A soft fade at each side of the view where the board goes on out of sight.
/// `content` is the whole board inside its scrollable.
fn edge_fades<'a>(app: &App, content: El<'a>) -> El<'a> {
    // The strips are drawn above everything else, so they stay away while a
    // popup covers the board.
    let covered = app.popup().is_some() || app.agent_popup().is_some();
    let strip = |left: bool| -> El<'a> {
        let (from, to) = if left {
            (BG, BG.scale_alpha(0.0))
        } else {
            (BG.scale_alpha(0.0), BG)
        };
        // A quarter turn runs the gradient from left to right.
        let fade = iced::gradient::Linear::new(std::f32::consts::FRAC_PI_2)
            .add_stop(0.0, from)
            .add_stop(1.0, to);
        let shade =
            container(Space::new().width(FADE).height(Fill)).style(move |_| container::Style {
                background: Some(iced::Background::Gradient(fade.into())),
                ..container::Style::default()
            });
        iced::widget::float(shade)
            .translate(move |strip, view| fade_shift(strip, view, left))
            .into()
    };
    let mut layers = stack![content];
    if !covered {
        layers = layers.push(
            row![strip(true), space::horizontal(), strip(false)]
                .width(Fill)
                .height(Fill),
        );
    }
    layers.into()
}

/// The middle of a repo's board, measured from the left of the first
/// board; `None` when the board is not on screen.
fn board_middle(shown: &[usize], index: usize, board_width: f32) -> Option<f32> {
    let place = shown.iter().position(|&repo| repo == index)?;
    Some(place as f32 * (board_width + GAP) + board_width / 2.0)
}

/// Every card is this tall, so the place of each one is known and sparks
/// can fly exactly from and to it.
const CARD_H: f32 = 151.0;
/// Two lines of title, including the font's leading.
const CARD_TITLE_H: f32 = sp::S36;
/// The progress part of a card with steps: a bar and the current step.
const STEPS_H: f32 = 34.0;
/// The line that shows a card is alive: activity and time in its column.
const LIFE_H: f32 = 20.0;
/// The plain line an agent sets under the title.
const LINE_H: f32 = sp::S18;

/// A card with steps is taller by its progress part; a card still on its
/// way, by its sign of life.
fn card_h(item: &Card) -> f32 {
    CARD_H + steps_h(item) + parts_h(item) + life_h(item) + line_h(item)
}

fn line_h(item: &Card) -> f32 {
    if item.design.status_line.is_empty() {
        0.0
    } else {
        LINE_H
    }
}

/// Height of the bar that shows percent done, on the open card.
const PROGRESS_H: f32 = 20.0;

/// The colour an agent chose for a card, from the fixed list.
fn accent_color(accent: card_design::Accent) -> Color {
    use card_design::Accent;
    match accent {
        Accent::Blue => BLUE,
        Accent::Violet => VIOLET,
        Accent::Pink => PINK,
        Accent::Teal => TEAL,
        Accent::Grey => GREY,
        Accent::Brown => BROWN,
    }
}

/// A thin bar and "40%".
fn progress_line<'a>(percent: u8, shown: f32, color: Color) -> El<'a> {
    // The bar eases to the number; the number is always the true one.
    let done = (shown.clamp(0.0, 100.0) * 10.0).round() as u16;
    let bar = row![
        container(Space::new())
            .width(Length::FillPortion(done))
            .height(z(sp::S4))
            .style(panel(color, color, radius::XS)),
        container(Space::new())
            .width(Length::FillPortion(1000 - done))
            .height(z(sp::S4)),
    ];
    let bar = container(bar)
        .width(Fill)
        .style(panel(LINE, LINE, radius::XS));
    container(
        row![
            bar,
            text(format!("{percent}%"))
                .size(z(SMALL))
                .color(MUTED)
                .wrapping(text::Wrapping::None)
        ]
        .spacing(z(sp::S8))
        .align_y(Center),
    )
    .padding([0.0, z(sp::S12)])
    .height(z(PROGRESS_H))
    .align_y(Center)
    .into()
}

fn life_h(item: &Card) -> f32 {
    if item.is_over() { 0.0 } else { LIFE_H }
}

/// Give the label exactly the space left by its siblings. Measure it with
/// its displayed font so that a wide letter cannot hide the ellipsis.
fn fitted_line<'a>(words: String, size: f32, font: iced::Font, tint: Color) -> El<'a> {
    fit::line(words, size, font, tint)
}

/// One line cut with an ellipsis to what the width it gets can hold.
fn one_line<'a>(words: String, size: f32, color: Color) -> El<'a> {
    fit::line(words, z(size), iced::Font::DEFAULT, color)
}

/// What the life line of a card says its agent is doing, if anything. Not
/// while it went quiet: the line says that instead.
fn live_words(project: &Project, item: &Card, now: u64) -> Option<String> {
    let agent = project.agent(item.worker)?;
    if card_design::quiet_for(item, agent, now).is_some() {
        return None;
    }
    card_design::live_line(item, agent).filter(|words| !words.is_empty())
}

/// What the agent is doing, or that it went quiet, and how long the card has
/// been in its column. While the card shows a problem, only the time: the
/// problem is said once, on its own line.
fn life_line<'a>(project: &'a Project, item: &'a Card, problem: bool) -> El<'a> {
    let now = crate::model::now();
    let agent = project.agent(item.worker);
    let quiet = agent.and_then(|agent| card_design::quiet_for(item, agent, now));
    let (words, color, since) = match quiet {
        _ if problem => (String::new(), TEXT, None),
        Some(secs) => (format!("Quiet for {}", metrics::span(secs)), ORANGE, None),
        None => (
            live_words(project, item, now).unwrap_or_default(),
            TEXT,
            agent.and_then(|agent| card_design::since(agent, now)),
        ),
    };
    let time = project
        .column_for(item)
        .and_then(|column| card_design::in_column(&column.name, item.updated, now))
        .unwrap_or_default();
    container(
        row![
            container(one_line(words, SMALL, color))
                .width(Fill)
                .height(z(15.0)),
            text(since.unwrap_or_default())
                .size(z(SMALL))
                .color(MUTED)
                .wrapping(text::Wrapping::None),
            text(time)
                .size(z(SMALL))
                .color(MUTED)
                .wrapping(text::Wrapping::None),
        ]
        .spacing(z(sp::S8))
        .align_y(Center),
    )
    .padding([0.0, z(sp::S12)])
    .height(z(LIFE_H))
    .clip(true)
    .into()
}

/// Height of one row of fields or links on a card, and of the badges row.
const PART_ROW_H: f32 = 17.0;
const BADGES_H: f32 = 26.0;

/// The part of a card that shows what its agent put there: badges, fields
/// and links.
fn parts_h(item: &Card) -> f32 {
    let d = &item.design;
    let badges = if d.badges.is_empty() { 0.0 } else { BADGES_H };
    badges + PART_ROW_H * (d.fields.len() + d.links.len()) as f32
}

/// Badges as small tags, a label and its value for each field, and each link
/// with its host. A link opens only when the user clicks it.
fn parts_view<'a>(item: &'a Card) -> El<'a> {
    let d = &item.design;
    let mut part = Column::new();
    if !d.badges.is_empty() {
        let mut tags = Row::new().spacing(z(sp::S4)).align_y(Center);
        for badge in &d.badges {
            let color = match badge.tone {
                card_design::Tone::Info => BLUE,
                card_design::Tone::Good => GREEN,
                card_design::Tone::Warn => ORANGE,
                card_design::Tone::Bad => RED,
            };
            tags = tags.push(pill(badge.text.clone(), color));
        }
        part = part.push(container(tags).height(z(BADGES_H)).clip(true));
    }
    for field in &d.fields {
        let line = row![
            text(format!("{}:", field.label))
                .size(z(SMALL))
                .color(MUTED)
                .wrapping(text::Wrapping::None),
            container(one_line(field.value.clone(), SMALL, TEXT)).width(Fill),
        ]
        .spacing(z(sp::S6));
        part = part.push(container(line).height(z(PART_ROW_H)).clip(true));
    }
    for link in &d.links {
        // The host comes first and is never cut (it is at most `MAX_HOST`
        // characters); only the label gives way.
        let host = card_design::link_host(&link.url).unwrap_or_default();
        let words = row![
            text(host)
                .size(z(SMALL))
                .color(BLUE)
                .font(bold())
                .wrapping(text::Wrapping::None),
            container(one_line(link.label.clone(), SMALL, BLUE)).width(Fill),
        ]
        .spacing(z(sp::S6));
        part = part.push(
            button(words)
                .padding(z(0.0))
                .height(z(PART_ROW_H))
                .width(Fill)
                .style(button::text)
                .on_press(Message::OpenLink(item.id, link.url.clone())),
        );
    }
    container(part)
        .padding([0.0, z(sp::S12)])
        .height(z(parts_h(item)))
        .clip(true)
        .into()
}

fn steps_h(item: &Card) -> f32 {
    if item.design.steps.is_empty() {
        0.0
    } else {
        STEPS_H
    }
}

/// One piece of the bar for each step, and "Step 3 of 5: Writing tests".
fn steps_line<'a>(app: &App, item: &'a Card, accent: Color) -> El<'a> {
    let steps = &item.design.steps;
    let mut bar = Row::new().spacing(z(sp::S4)).height(z(7.0)).align_y(Center);
    for (index, step) in steps.iter().enumerate() {
        // A step just ticked done: its piece grows taller for a moment and
        // fades from the accent to green.
        let pop = app.step_pop(item.id, index);
        let swell = (pop * std::f32::consts::PI).sin();
        let color = match step.state {
            StepState::Done => crate::style::mix(accent, GREEN, pop),
            StepState::Doing => accent,
            StepState::Failed => RED,
            StepState::Skipped => MUTED,
            StepState::Todo => LINE,
        };
        bar = bar.push(
            container(Space::new())
                .width(Fill)
                .height(z(4.0 + 3.0 * swell))
                .style(panel(color, color, radius::XS)),
        );
    }
    let now = one_line(card_design::current(steps), SMALL, TEXT);
    container(column![bar, container(now).width(Fill).height(z(17.0))].spacing(z(sp::S4)))
        .padding([0.0, z(sp::S12)])
        .height(z(STEPS_H))
        .clip(true)
        .into()
}

/// Lanes do not grow wider than this; wider cards only waste room.
const MAX_LANE: f32 = 330.0;
/// Lanes are at least this tall.
const MIN_LANE_H: f32 = 320.0;
/// Height of a lane's title bar on the plain board.
const LANE_HEAD: f32 = 44.0;
/// Height of the hint in a lane without cards: a short sentence and a
/// small button.
const HINT_H: f32 = 96.0;

/// Something in a lane: a card, or the place a card just left.
enum Item<'a> {
    Card(&'a Card),
    /// Title, seconds since it left, and how it left.
    Gone(String, f32, Left),
    /// The button under the newest finished cards: how many are older, and
    /// whether they show.
    Older(usize, bool),
    /// The button of a done column's archive: how many are in it, and whether
    /// it shows.
    Archive(usize, bool),
    /// The field that finds an archived card.
    Search,
    /// An archived card, while the archive shows. It is not counted.
    Past(&'a Card),
}

/// How many cards a done column shows before it folds the older ones.
const NEWEST_SHOWN: usize = 5;
/// Height of the button that folds them.
const OLDER_H: f32 = CONTROL_H;
/// The id of that button's item; no card has it.
const OLDER_ID: u64 = u64::MAX;
const ARCHIVE_ID: u64 = u64::MAX - 1;
const SEARCH_ID: u64 = u64::MAX - 2;
/// Height of the field that searches the archive.
const SEARCH_H: f32 = CONTROL_H;

/// Folds the older cards of a done column behind a button. The items are
/// newest first; the places cards just left do not count.
fn fold_older<'a>(
    app: &App,
    project: &Project,
    lane: u64,
    mut items: Vec<(u64, Item<'a>)>,
) -> Vec<(u64, Item<'a>)> {
    let done = project
        .column(lane)
        .is_some_and(|at| at.kind == Lane::Shipped);
    let cards = items
        .iter()
        .filter(|(_, item)| matches!(item, Item::Card(_)))
        .count();
    let older = cards.saturating_sub(NEWEST_SHOWN);
    if !done || older == 0 {
        return items;
    }
    let open = app.older_shown(lane);
    if !open {
        let mut seen = 0;
        items.retain(|(_, item)| {
            if !matches!(item, Item::Card(_)) {
                return true;
            }
            seen += 1;
            seen <= NEWEST_SHOWN
        });
    }
    items.push((OLDER_ID, Item::Older(older, open)));
    items
}

/// Adds the archive under a done column: its button and, while it shows, the
/// search field and the cards that match, newest first.
fn add_archive<'a>(
    app: &App,
    project: &'a Project,
    repos: &[usize],
    lane: u64,
    items: &mut Vec<(u64, Item<'a>)>,
) {
    let mut past: Vec<&Card> = project
        .cards
        .iter()
        .filter(|c| {
            c.is_archived()
                && repos.contains(&c.repo)
                && project.column_for(c).is_some_and(|at| at.id == lane)
        })
        .collect();
    if past.is_empty() {
        return;
    }
    let open = app.archive_shown(lane);
    items.push((ARCHIVE_ID, Item::Archive(past.len(), open)));
    if !open {
        return;
    }
    items.push((SEARCH_ID, Item::Search));
    past.sort_by(|a, b| b.updated.cmp(&a.updated).then(b.id.cmp(&a.id)));
    let words = app.archive_search.trim().to_lowercase();
    for card in past {
        let issue = card.issue.map_or(String::new(), |n| format!("#{n}"));
        let text = format!("{} {} {} {issue}", card.title, card.label, card.branch);
        if text.to_lowercase().contains(&words) {
            items.push((card.id, Item::Past(card)));
        }
    }
}

/// How many cards a lane draws, the folded ones too. The board shows
/// `stage::counts`; tests check the two agree.
#[cfg(test)]
fn cards_in(items: &[(u64, Item)]) -> usize {
    items
        .iter()
        .map(|(_, item)| match item {
            Item::Card(_) => 1,
            Item::Older(older, false) => *older,
            _ => 0,
        })
        .sum()
}

/// "Show 3 older", or the way back.
fn older_button<'a>(lane: u64, older: usize, open: bool) -> El<'a> {
    let words = if open {
        "Hide older".to_owned()
    } else {
        format!("Show {older} older")
    };
    quiet_button(words, Message::ToggleOlder(lane))
}

/// "Archive (3)", which opens and closes it.
fn archive_button<'a>(lane: u64, count: usize, open: bool) -> El<'a> {
    let words = if open {
        "Hide archive".to_owned()
    } else {
        format!("Archive ({count})")
    };
    quiet_button(words, Message::ToggleArchive(lane))
}

fn archive_search<'a>(app: &'a App) -> El<'a> {
    container(
        row![
            icon(Icon::Search, z(icon_size::SM), MUTED),
            text_input("Search the archive…", &app.archive_search)
                .on_input(Message::ArchiveSearch)
                .size(z(text_size::CAPTION))
                .padding(z(sp::S8)),
        ]
        .spacing(z(sp::S6))
        .align_y(Center),
    )
    .height(z(SEARCH_H))
    .into()
}

/// A wide, quiet button under a column's cards.
fn quiet_button<'a>(words: String, press: Message) -> El<'a> {
    button(
        container(text(words).size(z(text_size::CAPTION)).color(MUTED))
            .center_x(Fill)
            .center_y(Fill),
    )
    .width(Fill)
    .height(z(OLDER_H))
    .padding(0)
    .style(|_, status| {
        let over = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: over.then_some(iced::Background::Color(PANEL)),
            border: iced::Border {
                color: LINE,
                width: sp::HAIR,
                radius: radius::MD.into(),
            },
            ..button::Style::default()
        }
    })
    .on_press(press)
    .into()
}

/// What a lane shows, top to bottom, each with its id. The newest arrival
/// is on top.
fn lane_items<'a>(
    app: &App,
    project: &'a Project,
    repo: usize,
    column: u64,
) -> Vec<(u64, Item<'a>)> {
    plain_items(app, project, &[repo], column)
}

/// What a column shows for these repos, top to bottom, each with its id: the
/// cards, newest on top, and the places of cards that just left.
fn plain_items<'a>(
    app: &App,
    project: &'a Project,
    repos: &[usize],
    column: u64,
) -> Vec<(u64, Item<'a>)> {
    let mut all: Vec<(u64, u64, Item<'a>)> = project
        .cards
        .iter()
        .filter(|c| repos.contains(&c.repo) && app.reveal(c.id) > 0.0)
        .filter(|c| project.column_for(c).is_some_and(|l| l.id == column))
        .filter(|c| !c.is_archived())
        .map(|c| (c.updated, c.id, Item::Card(c)))
        .collect();
    for &repo in repos {
        for (id, updated, title, t, how) in app.ghosts(repo, column) {
            all.push((updated, id, Item::Gone(title, t, how)));
        }
    }
    all.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    let items = all.into_iter().map(|(_, id, item)| (id, item)).collect();
    let mut items = fold_older(app, project, column, items);
    add_archive(app, project, repos, column, &mut items);
    items
}

/// How far a card has opened in its place (0 to 1).
fn opened(app: &App, card: u64) -> f32 {
    app.reveal(card).min(app.arrive(card))
}

/// How tall a lane item is right now.
fn item_height(app: &App, id: u64, item: &Item) -> f32 {
    match item {
        Item::Card(card) => opened(app, id) * card_h(card),
        // The place stays open while the card shrinks and its spark
        // leaves, then closes.
        Item::Gone(_, t, how) => {
            // A merged card keeps its place while it celebrates.
            let wait = if *how == Left::Shipped {
                1.25
            } else {
                how.hold() + SHRINK + 0.15
            };
            let close = ((t - wait) / 0.45).clamp(0.0, 1.0);
            CARD_H * (1.0 - close * close * (3.0 - 2.0 * close))
        }
        Item::Older(..) | Item::Archive(..) => OLDER_H,
        Item::Search => SEARCH_H,
        Item::Past(card) => card_h(card),
    }
}

/// The board viewport in the overlay's unzoomed coordinates.
fn board_view(app: &App, size: iced::Size, inset: iced::Vector) -> iced::Rectangle {
    iced::Rectangle {
        x: (app.board_x() - inset.x) / z(1.0),
        y: (app.board_offset().y - inset.y) / z(1.0),
        width: size.width / z(1.0),
        height: size.height / z(1.0),
    }
}

/// The compact title line must be visible within both the lane and the
/// outer board scroll area. Dives and cheers still use the card's middle.
fn visible_slot(
    slot: iced::Rectangle,
    top: f32,
    bottom: f32,
    flight_view: Option<iced::Rectangle>,
) -> Option<iced::Rectangle> {
    let Some(view) = flight_view else {
        return (top..=bottom).contains(&slot.center_y()).then_some(slot);
    };
    let y = slot.y + sp::S12;
    let horizontal = view.x..view.x + view.width;
    (horizontal.contains(&slot.center_x())
        && y >= top.max(view.y)
        && y + map::FLY_LINE <= bottom.min(view.y + view.height))
    .then_some(slot)
}

/// The boxes of the items of one column that lie between `top` and
/// `bottom`: `x` and `width` are the column's, `y` is where its first item
/// starts. Trails pass under them (#466). A place a card left is only a gap.
fn item_boxes(
    app: &App,
    items: &[(u64, Item)],
    (x, width): (f32, f32),
    mut y: f32,
    (top, bottom): (f32, f32),
) -> Vec<iced::Rectangle> {
    let mut boxes = Vec::new();
    for (id, item) in items {
        let height = item_height(app, *id, item);
        let solid = !matches!(item, Item::Gone(..));
        if solid && height > 0.0 && y < bottom && y + height > top {
            boxes.push(iced::Rectangle {
                x,
                y,
                width,
                height,
            });
        }
        y += height + sp::S10;
    }
    boxes
}

/// The boxes of the cards on the shown boards, measured like [`slot_of`].
fn card_boxes(
    app: &App,
    project: &Project,
    shown: &[usize],
    lanes: &[columns::Lane<'_>],
    board_width: f32,
    lane_h: f32,
) -> Vec<iced::Rectangle> {
    let top = 1.0;
    let lane_top = top + LANE_HEAD + sp::HAIR / z(1.0);
    let mut boxes = Vec::new();
    for (place, &repo) in shown.iter().enumerate() {
        for lane in lanes.iter().filter(|l| !l.folded) {
            let column = lane.column.id;
            let x = place as f32 * (board_width + GAP) + 1.0 + lane.x + sp::S12;
            boxes.extend(item_boxes(
                app,
                &lane_items(app, project, repo, column),
                (x, lane.width - 2.0 * sp::S12),
                lane_top + sp::S12 - app.lane_offset(Some(repo), column),
                (lane_top, top + lane_h),
            ));
        }
    }
    boxes
}

/// Where a card sits, measured from the top-left corner of the boards. `card`
/// is its id; `None` means the top place of the column.
#[allow(clippy::too_many_arguments)]
fn slot_of(
    app: &App,
    project: &Project,
    shown: &[usize],
    lanes: &[columns::Lane<'_>],
    board_width: f32,
    lane_h: f32,
    repo: usize,
    column: u64,
    card: Option<u64>,
    flight_view: Option<iced::Rectangle>,
) -> Option<iced::Rectangle> {
    let place = shown.iter().position(|&r| r == repo)? as f32;
    let lane = lanes.iter().find(|l| l.column.id == column && !l.folded)?;
    let top = 1.0;
    let items = lane_items(app, project, repo, column);
    let index = match card {
        Some(id) => items.iter().position(|(other, _)| *other == id)?,
        None => 0,
    };
    let above: f32 = items[..index]
        .iter()
        .map(|(id, item)| item_height(app, *id, item) + sp::S10)
        .sum();
    let lane_top = top + LANE_HEAD + sp::HAIR / z(1.0);
    let y = lane_top + sp::S12 + above - app.lane_offset(Some(repo), column);
    let height = card
        .and_then(|id| project.cards.iter().find(|c| c.id == id))
        .map_or(CARD_H, card_h);
    let slot = iced::Rectangle {
        x: place * (board_width + GAP) + 1.0 + lane.x + sp::S12,
        y,
        width: lane.width - 2.0 * sp::S12,
        height,
    };
    visible_slot(slot, lane_top, top + lane_h, flight_view)
}

/// The colour of the column with this id.
fn color_of(project: &Project, column: u64) -> Color {
    project
        .columns
        .iter()
        .find(|c| c.id == column)
        .map_or(VIOLET, |c| column_color(c.kind))
}

/// The sparks that are flying into and across the boards right now.
fn sparks(
    app: &App,
    project: &Project,
    shown: &[usize],
    lanes: &[columns::Lane<'_>],
    board_width: f32,
    lane_h: f32,
    view: iced::Rectangle,
) -> Sparks {
    let mut all = Vec::new();
    let mut hops = Vec::new();
    // New workers land in the first column for work.
    let working = project.column_of(Lane::Working).map_or(0, |c| c.id);
    for (repo, flight) in app.dives() {
        let Some(slot) = slot_of(
            app,
            project,
            shown,
            lanes,
            board_width,
            lane_h,
            repo,
            working,
            None,
            None,
        ) else {
            continue;
        };
        // The map is a strip of its own above the boards: the new worker
        // comes in at the top of its board, under the strip.
        let x = board_middle(shown, repo, board_width).unwrap_or(slot.x + slot.width / 2.0);
        all.push(Spark {
            from: iced::Point::new(x, 0.0),
            dive: true,
            slot,
            flight,
            color: VIOLET,
        });
    }
    for (repo, from, to, card, flight, how) in app.hops() {
        let start = slot_of(
            app,
            project,
            shown,
            lanes,
            board_width,
            lane_h,
            repo,
            from,
            Some(card),
            Some(view),
        );
        let slot = slot_of(
            app,
            project,
            shown,
            lanes,
            board_width,
            lane_h,
            repo,
            to,
            Some(card),
            Some(view),
        );
        let (Some(start), Some(slot)) = (start, slot) else {
            continue;
        };
        if let Some(hop) = hop(app, project, card, start, slot, to, how, flight) {
            hops.push(hop);
        }
    }
    let mut cheers = Vec::new();
    for (repo, from, card, start, end) in app.cheers() {
        if let Some(slot) = slot_of(
            app,
            project,
            shown,
            lanes,
            board_width,
            lane_h,
            repo,
            from,
            Some(card),
            None,
        ) {
            // The finished work rises to the top of its board, towards
            // the lead in the strip above.
            let x = board_middle(shown, repo, board_width).unwrap_or(slot.x + slot.width / 2.0);
            cheers.push(Cheer {
                // The place it left is one plain card tall.
                slot: iced::Rectangle {
                    height: slot.height.min(CARD_H),
                    ..slot
                },
                start,
                end,
                lead: iced::Point::new(x, 0.0),
            });
        }
    }
    // Only a moving trail needs the cards it passes under.
    let cards = if all.is_empty() && cheers.is_empty() {
        Vec::new()
    } else {
        card_boxes(app, project, shown, lanes, board_width, lane_h)
    };
    Sparks {
        sparks: all,
        hops,
        cheers,
        cards,
        zoom: z(1.0),
        live: app.live(),
    }
}

/// The top bar of a project, in groups: the project list button and the
/// name; the two pages; which repos show; the view tools (map, fit); the
/// app tools (refresh, settings); and the chat button. `width` is the room
/// it has. Every button says on hover what it does, with its key if it has
/// one.
fn project_header<'a>(app: &'a App, project: &'a Project, width: f32) -> El<'a> {
    use crate::shortcuts::Shortcut;
    // The repo buttons side by side, when there is room for them.
    let repos_width = if project.repos.len() < 2 {
        0.0
    } else {
        150.0
            + project
                .repos
                .iter()
                .map(|repo| 50.0 + repo.name.chars().count() as f32 * 8.0)
                .sum::<f32>()
    };
    // Six named buttons need about 320 px more than six bare icons.
    let fixed = 960.0 + project.name.chars().count() as f32 * 10.0;
    let compact = width < fixed;
    // The two pages keep their names in a bar this wide (a 1280 px window).
    let page_names = width >= PAGE_NAMES_FROM;
    let page = |which: Icon, label: &'static str, hint: String, page: Page| -> El<'a> {
        let on = app.page == page;
        let tint = if on { CHOSEN_INK } else { MUTED };
        let face: El<'a> = if page_names {
            labeled(which, label, tint).into()
        } else {
            icon(which, icon_size::MD, tint)
        };
        tip(
            button(container(face).center_y(Fill))
                .height(CONTROL_H)
                .padding([0.0, sp::S12])
                .style(nav(on))
                .on_press(Message::ShowPage(page)),
            hint,
        )
    };
    // The name gives way first: it is cut off before any button is.
    let name = text(&project.name)
        .size(text_size::SUBHEAD)
        .font(bold())
        .wrapping(text::Wrapping::None);
    // "All repos" or one repo: buttons side by side in a wide bar, else a
    // dropdown; only a very tight bar (a rail opened by hand in a small
    // window) leaves it out, to keep the project name readable.
    let repos: Option<El<'a>> = if project.repos.len() < 2 {
        None
    } else if width >= fixed + repos_width {
        Some(switcher(app, project))
    } else if width >= REPO_MENU_FROM {
        Some(repo_menu(app, project))
    } else {
        None
    };
    // A newer version is out: one click on this installs it. It shows
    // even when the project list, with its update card, is closed.
    let update: Option<El<'a>> = match &app.update {
        Some(release) if !release.zip.is_empty() => Some(tip(
            button(center(icon(
                Icon::Down,
                icon_size::MD,
                if app.updating { MUTED } else { GREEN },
            )))
            .width(CONTROL_H)
            .height(CONTROL_H)
            .padding(0)
            .style(|_, status| button::Style {
                background: Some(iced::Background::Color(GREEN.scale_alpha(
                    if matches!(status, button::Status::Hovered | button::Status::Pressed) {
                        alpha::EDGE
                    } else {
                        alpha::TINT
                    },
                ))),
                border: iced::Border {
                    color: GREEN.scale_alpha(alpha::STRONG),
                    width: sp::HAIR,
                    radius: radius::MD.into(),
                },
                ..button::Style::default()
            })
            .on_press_maybe((!app.updating).then_some(Message::UpdateNow)),
            if app.updating {
                "Updating…"
            } else {
                "A new version is out: update and restart"
            },
        )),
        _ => None,
    };
    // The result of a look by hand shows by the button for a few seconds,
    // only when there is room for it; the tooltip always has it.
    let refresh_note: Option<El<'a>> = (app.check_result_at.is_some()
        && !compact
        && width >= fixed + repos_width + 220.0)
        .then(|| {
            text(refresh_words(app))
                .size(text_size::CAPTION)
                .color(if app.check_failed { ORANGE } else { GREEN })
                .wrapping(text::Wrapping::None)
                .into()
        });
    let shortcut = crate::shortcuts::keys;
    let mut bar_row = Row::new()
        .push(header_button(
            app,
            Icon::PanelLeft,
            words::PROJECTS,
            (app.state.sidebar_open, false),
            compact,
            Message::TogglePane(Side::Left),
            if app.state.sidebar_open {
                words::HIDE_PROJECTS
            } else {
                words::SHOW_PROJECTS
            },
        ))
        .push(if compact {
            El::from(container(name).width(Fill).clip(true))
        } else {
            El::from(name)
        })
        // Two pages: the board, or the plan with every issue.
        .push(group(
            row![
                page(
                    Icon::Grid,
                    words::BOARD,
                    words::with_keys(words::SHOW_BOARD, &shortcut(Shortcut::Boards)),
                    Page::Board
                ),
                page(
                    Icon::List,
                    words::PLAN,
                    words::with_keys(words::SHOW_PLAN, &shortcut(Shortcut::Plan)),
                    Page::Plan
                ),
            ]
            .spacing(sp::S4),
        ));
    if let Some(repos) = repos {
        bar_row = bar_row.push(repos);
    }
    // The command palette, so its key is one hover away. A tight bar
    // leaves it out; the key still works.
    if page_names {
        bar_row = bar_row.push(tip(
            button(container(labeled(Icon::Search, words::FIND, MUTED)).center_y(Fill))
                .height(CONTROL_H)
                .padding([0.0, sp::S12])
                .style(nav(false))
                .on_press(Message::Shortcut(Shortcut::Palette)),
            format!(
                "{}. {}",
                words::with_keys(words::FIND_HINT, &shortcut(Shortcut::Palette)),
                words::with_keys(words::NEXT_HINT, &shortcut(Shortcut::Next)),
            ),
        ));
    }
    if !compact {
        bar_row = bar_row.push(space::horizontal());
    }
    if let Some(update) = update {
        bar_row = bar_row.push(update);
    }
    // How the board shows: with or without the map, and fitted.
    bar_row = bar_row.push(group(
        row![
            header_button(
                app,
                Icon::Map,
                words::MAP,
                (app.state.show_map, false),
                compact,
                Message::ToggleMap,
                if app.state.show_map {
                    words::HIDE_MAP
                } else {
                    words::SHOW_MAP
                }
            ),
            header_button(
                app,
                Icon::Fit,
                words::FIT,
                (false, false),
                compact,
                Message::FitBoard,
                words::FIT_BOARD
            ),
        ]
        .spacing(sp::S4),
    ));
    if let Some(note) = refresh_note {
        bar_row = bar_row.push(note);
    }
    bar_row = bar_row
        .push(header_button(
            app,
            Icon::Refresh,
            words::REFRESH,
            (app.checking, app.checking),
            compact,
            Message::RefreshAll,
            refresh_words(app),
        ))
        .push(header_button(
            app,
            Icon::Settings,
            words::SETTINGS,
            (app.settings.is_some(), false),
            compact,
            Message::OpenSettings,
            words::with_keys(words::PROJECT_SETTINGS, &shortcut(Shortcut::Settings)),
        ))
        .push(header_button(
            app,
            Icon::PanelRight,
            words::CHAT,
            (app.state.chat_open, false),
            compact,
            Message::TogglePane(Side::Right),
            if app.state.chat_open {
                words::HIDE_CHAT
            } else {
                words::SHOW_CHAT
            },
        ));
    bar(bar_row
        .spacing(if compact { sp::S8 } else { sp::S14 })
        .align_y(Center))
}

/// The bar shows the page names from this width (a 1280 px window with
/// the project list folded).
const PAGE_NAMES_FROM: f32 = 700.0;
/// The bar shows the repo dropdown from this width, which leaves the
/// project name at least 12 letters.
const REPO_MENU_FROM: f32 = 760.0;

/// Buttons that belong together, on one quiet strip.
fn group<'a>(content: impl Into<El<'a>>) -> El<'a> {
    container(content)
        .padding(sp::S4)
        .style(panel(PANEL, LINE, radius::LG))
        .into()
}

/// A pick list measures its longest option. Keep the toolbar usable for
/// long names, and keep even identical labels tied to the right repo.
#[derive(Clone, PartialEq)]
struct RepoChoice {
    repo: Option<usize>,
    label: String,
}

impl std::fmt::Display for RepoChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

fn repo_choices(project: &Project) -> Vec<RepoChoice> {
    let all = all_repos(project);
    let mut choices = vec![RepoChoice {
        repo: None,
        label: all.to_owned(),
    }];
    let mut names = std::collections::HashSet::from([all]);
    let number = project
        .repos
        .iter()
        .any(|repo| !names.insert(repo.name.as_str()));
    for (at, repo) in project.repos.iter().enumerate() {
        let short = cut_cells(&repo.name, 14);
        let label = if number || short != repo.name {
            format!("{} ? {}", at + 1, cut_cells(&repo.name, 11))
        } else {
            short.into_owned()
        };
        choices.push(RepoChoice {
            repo: Some(at),
            label,
        });
    }
    choices
}

/// "All repos" or one repo, as a dropdown: for a bar too narrow for the
/// repo buttons side by side.
fn repo_menu<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let options = repo_choices(project);
    let picked = options
        .iter()
        .find(|item| item.repo == app.focus)
        .unwrap_or(&options[0])
        .clone();
    tip_at(
        iced::widget::pick_list(options, Some(picked), |choice: RepoChoice| {
            Message::Focus(choice.repo)
        })
        .text_size(text_size::LABEL)
        .padding([sp::S6, sp::S12])
        .style(|theme, status| {
            let mut look = iced::widget::pick_list::default(theme, status);
            let lit = !matches!(status, iced::widget::pick_list::Status::Active);
            look.text_color = TEXT;
            look.handle_color = MUTED;
            look.background = (if lit { CARD_HOVER } else { PANEL }).into();
            look.border = iced::Border {
                color: if lit {
                    VIOLET.scale_alpha(alpha::STRONG)
                } else {
                    LINE
                },
                width: sp::HAIR,
                radius: radius::LG.into(),
            };
            look
        })
        .menu_style(|_| iced::overlay::menu::Style {
            background: CARD.into(),
            border: iced::Border {
                color: LINE,
                width: sp::HAIR,
                radius: radius::MD.into(),
            },
            text_color: TEXT,
            selected_text_color: TEXT,
            selected_background: VIOLET.scale_alpha(alpha::FILL).into(),
            shadow: crate::style::SHADOW_CARD,
        }),
        // A tooltip below the button would cover the first menu item.
        words::PICK_REPOS,
        iced::widget::tooltip::Position::Right,
    )
}

/// The first choice of the repo switcher.
fn all_repos(project: &Project) -> &'static str {
    if project.repos.len() > MAX_BOARDS {
        words::FIRST_REPOS
    } else {
        words::ALL_REPOS
    }
}

/// Size the columns for both the current view and a lead's destination
/// after the chat opens. The extra inset keeps the edge arrow off cards.
fn board_lanes<'a>(
    app: &'a App,
    project: &'a Project,
    shown: &[usize],
    viewport: f32,
) -> (Vec<columns::Lane<'a>>, f32) {
    let width = (viewport - 2.0 * PAD) / app.state.board_zoom;
    let count = shown.len().max(1) as f32;
    let share = (width - (count - 1.0) * GAP) / count;
    let (lanes, inner) = columns::lanes(
        app,
        project,
        shown,
        share - 2.0,
        width - PAD / app.state.board_zoom - 2.0,
        Some(MAX_LANE),
    );
    (lanes, inner + 2.0)
}

/// A hidden board has no offset. A visible board may move when opening
/// chat changes how many columns fit on a page. Aim at its final position.
pub(crate) fn lead_target(app: &App, repo: usize, viewport: f32) -> Option<f32> {
    let project = app.project()?;
    let shown = shown_repos(app, project);
    let place = shown.iter().position(|&r| r == repo)?;
    let width = app
        .board_width()
        .unwrap_or_else(|| {
            // With no window event yet, only the strip's viewport is known.
            let right = app.pane(Side::Right);
            let extra = if right > 0.01 {
                app.pane_width(Side::Right) * (1.0 - right)
            } else {
                app.panes().chat.room()
            };
            viewport - extra
        })
        .max(1.0);
    let (_, board) = board_lanes(app, project, &shown, width);
    let zoom = app.state.board_zoom;
    let stride = (board + GAP) * zoom;
    let total = shown.len() as f32 * stride - GAP * zoom;
    let first = crate::SLACK.0 + PAD + ((width - 2.0 * PAD - total) / 2.0).max(0.0);
    let boards: Vec<_> = (0..shown.len())
        .map(|i| {
            let left = first + i as f32 * stride;
            crate::board::Span {
                id: i as u64,
                left,
                right: left + board * zoom,
            }
        })
        .collect();
    Some(crate::board::jump(&boards, boards[place], width))
}

fn project_view<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let header = container(iced::widget::responsive(move |size| {
        project_header(app, project, size.width)
    }))
    .height(BAR);
    let body = iced::widget::responsive(move |size| {
        // The map is a short strip of its own on top, scaled to the width
        // apart from the board zoom, so the whole team is always in view.
        let shown = shown_repos(app, project);
        let mut team = map_view(app, project, &shown);
        let drawing = team.frame(size.width);
        let strip_h = strip_height(drawing, size.width);
        if project.columns.is_empty() {
            let strip = map_strip(app, team, drawing, strip_h);
            return column![strip, empty::project(project)].into();
        }
        let size = iced::Size::new(
            size.width,
            (size.height - strip_h - columns::SUMMARY_H).max(0.0),
        );
        let boards_count = shown.len().max(1) as f32;
        // Columns the user collapsed take little room.
        let open = project
            .columns
            .iter()
            .filter(|c| project.shows(c) && c.folded != Some(true))
            .count()
            .max(1);
        // Remember the zoom at which every board would fit side by side
        // and in height, for the Fit button.
        let needed = boards_count * min_board(open) + (boards_count - 1.0) * GAP;
        let tall = MIN_LANE_H + 8.0;
        let all_lanes = open as f32;
        let room_w = size.width - 2.0 * PAD;
        let room_h = size.height - 2.0 * PAD;
        // The widest the boards ever get, with every lane in one row.
        let widest =
            boards_count * (all_lanes * (MAX_LANE + 1.0) + 1.0) + (boards_count - 1.0) * GAP;
        let fit = if room_w > widest {
            // Room to spare: grow until the boards fill the window.
            (room_w / widest).min(room_h / tall)
        } else {
            (room_w / needed).min(room_h / tall).min(1.0)
        };
        // Fit never makes card text too small to read: past that, the
        // boards scroll instead.
        app.fit
            .set(((fit * 100.0).floor() / 100.0).clamp(min_fit(), 2.0));
        let (lanes, board_width) = board_lanes(app, project, &shown, size.width);
        let width = boards_count * board_width + (boards_count - 1.0) * GAP;
        // Lanes take the room that is left under the map, so the cards
        // scroll inside their lane and the lanes stay put.
        let room = (size.height - 2.0 * PAD) / z(1.0) - 6.0;
        let lane_h = room.floor().max(MIN_LANE_H);
        let boards = Row::with_children(
            shown
                .iter()
                .map(|&repo| board(app, project, repo, &lanes, board_width, lane_h)),
        )
        .spacing(z(GAP));
        // Boards narrower than the window sit in its middle. Around them is
        // some empty room, so the view can be dragged freely, but not far.
        let spare = ((size.width - 2.0 * PAD - z(width)) / 2.0).max(0.0);
        let (slack_x, slack_y) = crate::SLACK;
        // How far the view can scroll, and where the boards lie in it.
        app.board_max_x
            .set((2.0 * (PAD + slack_x + spare) + z(width) - size.width).max(0.0));
        app.board_rows
            .set((PAD + slack_y, PAD + slack_y + z(6.0 + lane_h), size.height));
        let inset = iced::Vector::new(PAD + slack_x + spare, PAD + slack_y);
        let effects = canvas(sparks(
            app,
            project,
            &shown,
            &lanes,
            board_width,
            lane_h,
            board_view(app, size, inset),
        ))
        .width(Fill)
        .height(Fill);
        let content = edge_fades(app, stack![boards, effects].into());
        let boards = scrollable(container(content).padding(Padding {
            top: inset.y,
            bottom: inset.y,
            left: inset.x,
            right: inset.x,
        }))
        .id(BOARD)
        .on_scroll(|view| Message::BoardScrolled(view.absolute_offset()))
        .direction(scrollable::Direction::Both {
            vertical: scrollable::Scrollbar::new()
                .width(sp::S4)
                .scroller_width(sp::S4),
            horizontal: scrollable::Scrollbar::new()
                .width(sp::S4)
                .scroller_width(sp::S4),
        })
        .width(Fill)
        .height(Fill);
        let boards = quiet_board(app, boards);
        let origins: Vec<f32> = (0..shown.len())
            .map(|place| slack_x + PAD + spare + place as f32 * z(board_width + GAP) + z(1.0))
            .collect();
        let spans = columns::spans(&lanes, &origins);
        let strip = map_strip(app, team, drawing, strip_h);
        column![
            strip,
            columns::around(
                app,
                project,
                &shown,
                &lanes,
                spans,
                size.width,
                boards.into(),
            )
        ]
        .into()
    });
    let body: El<'a> = if app.page == Page::Plan {
        plan::view(app, project)
    } else if project.repos.is_empty() || (!app.state.show_map && project.columns.is_empty()) {
        empty::project(project)
    } else if !app.state.show_map {
        plain_board(app, project)
    } else {
        body.into()
    };
    // The board's one summary, with what the last scheduled check saw, is
    // the row of column counts above the boards (`columns::around`).
    column![header, hline(), body]
        .width(Fill)
        .height(Fill)
        .into()
}

/// The tasks the leads planned: what waits, what runs and what is merged.
fn queue_box<'a>(project: &'a Project) -> El<'a> {
    /// Only the newest merged tasks are listed.
    const DONE_SHOWN: usize = 8;
    let running = |item: &&crate::queue::Item| {
        !item.merged && project.cards.iter().any(|c| Some(c.id) == item.card)
    };
    let queued: Vec<_> = project.queue.iter().filter(|i| i.waiting()).collect();
    let working: Vec<_> = project.queue.iter().filter(running).collect();
    let mut done: Vec<_> = project.queue.iter().filter(|i| i.merged).collect();
    done.drain(..done.len().saturating_sub(DONE_SHOWN));

    let mut list = column![text("Task queue").size(text_size::TITLE).font(bold())].spacing(sp::S8);
    for (name, items, color) in [
        ("Queued", queued, ORANGE),
        ("Running", working, BLUE),
        ("Done", done, VIOLET),
    ] {
        for item in items {
            let after: Vec<String> = item.after.iter().map(|n| format!("#{n}")).collect();
            let why = item
                .waiting()
                .then(|| crate::queue::blocked(project, item))
                .flatten();
            let (name, color, note) = match why {
                // The breaker is open: only the user can try it again.
                None if item.broken() => ("Needs you", RED, item.broken_line()),
                Some(why) => ("Blocked", RED, format!("Blocked: {why}")),
                None if item.waiting() && !after.is_empty() => {
                    (name, color, format!("after {}", after.join(", ")))
                }
                None => (name, color, String::new()),
            };
            let mut about =
                column![text(format!("#{} {}", item.issue, item.title)).size(text_size::LABEL)]
                    .spacing(sp::S2);
            if !note.is_empty() {
                about = about.push(text(note).size(text_size::CAPTION).color(MUTED));
            }
            list = list.push(
                row![
                    container(pill(name.to_owned(), color)).width(90),
                    about.width(Fill),
                ]
                .spacing(sp::S8)
                .align_y(Center),
            );
        }
    }
    container(list)
        .width(Fill)
        .padding(sp::S20)
        .style(panel(PANEL, LINE, radius::LG))
        .into()
}

/// What an agent on the map is doing, in a word or two. A team lead that
/// waits while its workers work says how many work: "3 working".
pub(crate) fn map_state(project: &Project, agent: &Agent) -> (String, Mood) {
    let attention = status::of_agent(project, agent).attention();
    let (word, mood) = if attention == Some(Attention::NeedsYou) {
        ("needs you", Mood::NeedsUser)
    } else if agent.busy {
        ("working", Mood::Busy)
    } else if attention == Some(Attention::Problem) {
        ("problem", Mood::NeedsUser)
    } else if attention == Some(Attention::Waiting) {
        ("waiting", Mood::NeedsUser)
    } else if let Role::Lead { repo } = agent.role {
        let working = project
            .agents
            .iter()
            .filter(|a| a.busy && matches!(a.role, Role::Worker { repo: r, .. } if r == repo))
            .count();
        if working > 0 {
            return (words::workers_working(working), Mood::Busy);
        }
        (words::READY, Mood::Idle)
    } else {
        (words::READY, Mood::Idle)
    };
    (word.to_owned(), mood)
}

/// The lowest board zoom Fit picks: card text stays at least
/// [`map::MIN_TEXT`] pixels high.
pub(crate) fn min_fit() -> f32 {
    (map::MIN_TEXT / text_size::CAPTION * 100.0).ceil() / 100.0
}

/// How tall the map strip is for a drawing of this size: a thin scroll bar
/// joins it when the drawing is wider than the strip.
fn strip_height(drawing: iced::Size, width: f32) -> f32 {
    let bar = if drawing.width > width + 0.5 {
        sp::S6
    } else {
        0.0
    };
    drawing.height.ceil() + bar
}

/// The map strip: the drawing, scrolled sideways when it is wider than
/// the window. Its cache lives in the view, so a new framing draws anew.
fn map_strip<'a>(app: &'a App, mut team: MapView, drawing: iced::Size, height: f32) -> El<'a> {
    // A busy agent's orbit spins fast: the map then asks for its own frames.
    // Otherwise it stays as drawn at this rebuild, cached between redraws.
    let live = app.live()
        && team
            .chief
            .iter()
            .chain(&team.leads)
            .any(|n| n.mood == Mood::Busy);
    team.idle = (!live).then(|| {
        let time = if app.live() {
            crate::ambient::clock()
        } else {
            0.0
        };
        (time, canvas::Cache::new())
    });
    let map = canvas(team)
        .width(Length::Fixed(drawing.width))
        .height(Length::Fixed(drawing.height));
    let map = scrollable(crate::ambient::animate(map, live))
        .direction(scrollable::Direction::Horizontal(
            scrollable::Scrollbar::new()
                .width(sp::S4)
                .scroller_width(sp::S4),
        ))
        .width(Fill)
        .height(Fill);
    container(map).width(Fill).height(height).into()
}

/// The orchestrator and the leads, not yet placed: see [`MapView::frame`].
fn map_view(app: &App, project: &Project, shown: &[usize]) -> MapView {
    let mood = |agent: &Agent| {
        if status::of_agent(project, agent).needs_you() {
            Mood::NeedsUser
        } else if agent.busy {
            Mood::Busy
        } else {
            Mood::Idle
        }
    };
    let state_word = |agent: &Agent| map_state(project, agent);
    let mut leads = Vec::new();
    let mut flows = Vec::new();
    for (index, repo) in project.repos.iter().enumerate() {
        let Some(agent) = project.lead_of(index) else {
            continue;
        };
        let moons: Vec<_> = project
            .cards
            .iter()
            .filter(|c| c.repo == index && !c.is_over())
            .map(|c| column_color(c.kind))
            .collect();
        let workers = moons.len();
        leads.push(Node {
            id: agent.id,
            x: 0.0,
            title: repo.name.clone(),
            state: state_word(agent),
            info: words::tasks(workers),
            mood: mood(agent),
            selected: app.selected == Some(agent.id),
            dim: !shown.contains(&index),
            mark: Some(agent.spec.provider),
            repo: Some(index),
            moons,
        });
        flows.push(Flow {
            pulse: app.pulse(agent.id),
            births: app.births(agent.id),
        });
    }
    let chief = project.chief().map(|agent| Node {
        id: agent.id,
        x: 0.0,
        title: "Orchestrator".to_owned(),
        state: state_word(agent),
        info: words::model(&agent.spec),
        mark: Some(agent.spec.provider),
        mood: mood(agent),
        selected: app.selected == Some(agent.id),
        dim: false,
        repo: None,
        moons: Vec::new(),
    });
    MapView {
        viewport: 0.0,
        chief,
        leads,
        flows,
        idle: None,
        zoom: 1.0,
    }
}

/// "All repos" or one repo: which boards are on screen.
fn switcher<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    if project.repos.len() < 2 {
        return Space::new().width(0).height(0).into();
    }
    // The same chosen look as the other buttons of the bar.
    let chip = |which: Icon, label: &'a str, active: bool, message: Message| {
        let tint = if active { CHOSEN_INK } else { MUTED };
        button(labeled(which, label, tint))
            .padding([sp::S6, sp::S12])
            .style(nav(active))
            .on_press(message)
    };
    let all_label = all_repos(project);
    let mut chips = row![chip(
        Icon::Grid,
        all_label,
        app.focus.is_none(),
        Message::Focus(None)
    )]
    .spacing(sp::S4);
    for (index, repo) in project.repos.iter().enumerate() {
        chips = chips.push(chip(
            Icon::Folder,
            &repo.name,
            app.focus == Some(index),
            Message::Focus(Some(index)),
        ));
    }
    container(chips)
        .padding(sp::S4)
        .style(panel(PANEL, LINE, radius::LG))
        .into()
}

/// A column's title bar: a dot, the name, the number of cards and the button
/// that collapses it.
fn head<'a>(
    app: &'a App,
    lane: &columns::Lane<'a>,
    cards: usize,
    flash: f32,
    height: f32,
    corners: (bool, bool),
) -> El<'a> {
    let column = lane.column;
    let tint = column_color(column.kind);
    // A column that waits for the user stays open.
    let fold = if column.kind == Lane::NeedsYou && cards > 0 {
        Space::new().width(0).into()
    } else {
        columns::fold_button(column.id)
    };
    container(
        row![
            // A dot with a soft ring in the column's colour.
            container(
                container(Space::new().width(z(sp::S8)).height(z(sp::S8))).style(panel(
                    mix(tint, LIGHT, flash),
                    mix(tint, LIGHT, flash),
                    radius::ROUND
                ))
            )
            .center_x(z(sp::S18))
            .center_y(z(sp::S18))
            .style(wash(tint, 0.18 + 0.3 * flash, radius::ROUND)),
            columns::title(app, column, lane.width, mix(TEXT, tint, flash)),
            space::horizontal(),
            container(lane_count(
                column,
                cards,
                mix(TEXT, tint, 0.5 + 0.5 * flash)
            ))
            .padding([z(sp::S2), z(sp::S8)])
            .style(wash(tint, 0.14 + 0.22 * flash, radius::ROUND)),
            fold,
        ]
        .spacing(z(sp::S10))
        .align_y(Center),
    )
    .width(Fill)
    .height(z(height))
    .padding([z(0.0), z(sp::S12)])
    .align_y(Center)
    // The title bar has its own colour: the panel with a wash of the
    // column's colour.
    .style(move |_| container::Style {
        background: Some(iced::Background::Color(mix(
            PANEL,
            tint,
            0.05 + 0.2 * flash,
        ))),
        border: iced::Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: iced::border::Radius {
                top_left: if corners.0 { radius::LG } else { 0.0 },
                top_right: if corners.1 { radius::LG } else { 0.0 },
                bottom_right: 0.0,
                bottom_left: 0.0,
            },
        },
        ..container::Style::default()
    })
    .into()
}

/// The map has one lane per repo, the plain board one for all repos.
/// Track both without rebuilding just because an opening card grew.
fn lane_scroll<'a>(app: &App, list: Column<'a, Message>, repo: Option<usize>, id: u64) -> El<'a> {
    let cards = scrollable(list)
        .width(Fill)
        .height(Fill)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(sp::S4)
                .scroller_width(sp::S4),
        ))
        .on_scroll(move |view| Message::LaneScrolled(repo, id, view.absolute_offset().y / z(1.0)));
    let cards = crate::quiet::only(cards, app.lane_offset(repo, id), |message| match message {
        Message::LaneScrolled(.., at) => Some(*at),
        _ => None,
    });
    // A lane scrolled sideways out of the board shows none of its cards:
    // their spinners ask for no frames (#526).
    crate::ambient::hush(cards, false)
}

/// One repo's board: its columns in one frame with thin lines between them.
fn board<'a>(
    app: &'a App,
    project: &'a Project,
    repo: usize,
    lanes: &[columns::Lane<'a>],
    board_width: f32,
    lane_h: f32,
) -> El<'a> {
    // The board lights up when a new worker lands on it.
    let lit = project
        .lead_of(repo)
        .map(|lead| app.landing(lead.id))
        .unwrap_or(0.0);
    let working = project.column_of(Lane::Working).map(|c| c.id);
    // A board with no tasks asks for a first one in its first open column.
    let board_empty = !project.cards.iter().any(|c| c.repo == repo);
    let first_open = lanes.iter().find(|l| !l.folded).map(|l| l.column.id);
    let repo_name = project.repos.get(repo).map(|r| r.name.as_str());
    let slides = columns::slides(app, lanes);
    // `corners` says which top corners of the board this column touches, so
    // its title bar follows the round frame; `last` takes what is left.
    let lane_view = |lane: &columns::Lane<'a>, corners: (bool, bool), last: bool| -> El<'a> {
        let setup = lane.column;
        let items = lane_items(app, project, repo, setup.id);
        let count = crate::stage::in_column(project, &[repo], setup.id);
        let tint = column_color(setup.kind);
        // The title lights up when a card arrives in this column.
        let flash = app
            .lane_flash(repo, setup.id)
            .max(if working == Some(setup.id) { lit } else { 0.0 });
        if lane.folded {
            return columns::strip(lane, count, flash);
        }
        let mut list = Column::new().spacing(z(sp::S10)).padding(z(sp::S12));
        if items.is_empty() {
            let first = first_open == Some(setup.id);
            list = list.push(
                container(empty::lane(
                    &setup.meaning,
                    setup.kind,
                    board_empty,
                    first,
                    repo_name,
                ))
                .width(Fill)
                .height(z(HINT_H))
                .padding([z(sp::S6), z(sp::S4)])
                .clip(true),
            );
        }
        for (id, item) in items {
            let height = item_height(app, id, &item);
            match item {
                Item::Card(card) => list = list.push(card_view(app, project, card)),
                Item::Older(older, open) => list = list.push(older_button(setup.id, older, open)),
                Item::Archive(count, open) => {
                    list = list.push(archive_button(setup.id, count, open))
                }
                Item::Search => list = list.push(archive_search(app)),
                Item::Past(card) => list = list.push(card_view(app, project, card)),
                // A card that left: a moving one folds up and flies off to
                // its new place; a removed one shrinks away and fades.
                Item::Gone(title, t, how) => {
                    list = list.push(gone_view(
                        app,
                        id,
                        title,
                        t,
                        how,
                        tint,
                        height,
                        lane.width - 2.0 * sp::S12,
                    ));
                }
            }
        }
        let cards = lane_scroll(app, list, Some(repo), setup.id);
        let head = head(app, lane, count, flash, LANE_HEAD, corners);
        column![head, hline(), cards]
            .width(if last {
                Fill
            } else {
                Length::Fixed(z(lane.width))
            })
            .height(Fill)
            .into()
    };
    let mut row = Row::new().height(z(lane_h));
    let whole = lanes.iter().all(|l| l.grow >= 1.0);
    for (place, (lane, slide)) in lanes.iter().zip(slides).enumerate() {
        if place > 0 {
            row = row.push(vline());
        }
        let last = whole && !lane.folded && place + 1 == lanes.len();
        let corners = (place == 0, place + 1 == lanes.len());
        let content = lane_view(lane, corners, last);
        row = row.push(columns::frame(app, content, lane, slide));
    }
    container(row)
        .width(z(board_width))
        .height(Length::Shrink)
        .padding(z(sp::HAIR))
        .clip(true)
        .style(move |_| container::Style {
            // A shade lighter than the area around the boards.
            background: Some(iced::Background::Color(LANE)),
            border: iced::Border {
                color: mix(LINE, VIOLET, lit),
                width: sp::HAIR + lit,
                radius: radius::XL.into(),
            },
            shadow: iced::Shadow {
                color: VIOLET.scale_alpha(0.5 * lit),
                offset: iced::Vector::ZERO,
                blur_radius: 30.0 * lit,
            },
            ..container::Style::default()
        })
        .into()
}

/// Card `card` flying from its old place `from` to `to` in column `column`:
/// a compact copy of the card in the colour of the stage it goes to, with
/// its title cut once for the flight (#471).
#[allow(clippy::too_many_arguments)]
fn hop(
    app: &App,
    project: &Project,
    card: u64,
    from: iced::Rectangle,
    to: iced::Rectangle,
    column: u64,
    how: Left,
    flight: map::Flight,
) -> Option<Hop> {
    Some(Hop {
        from,
        to,
        flight,
        accent: hop_color(project, column, how),
        title: flying_title(app, card, from.width.min(to.width))?,
    })
}

/// The colour of the stage a card on its way to column `to` goes to.
fn hop_color(project: &Project, to: u64, how: Left) -> Color {
    match how {
        Left::Ended(outcome) => outcome_color(outcome),
        _ => color_of(project, to),
    }
}

/// The title of card `card` flying to another column, cut once to one line
/// of a flying card `width` wide (#471).
fn flying_title(app: &App, card: u64, width: f32) -> Option<Arc<str>> {
    app.fly_title(card, map::fly_room(width), |title, room| {
        // Canvas text honours hard line breaks even with unlimited width.
        let line = title.split_whitespace().collect::<Vec<_>>().join(" ");
        fit::ellipsize(&line, |s| {
            words_width(s, text_size::BODY, semibold(), f32::INFINITY) <= room
        })
    })
}

/// A card that left its lane. A moving one folds up into the compact card
/// that then flies to its new place, drawn on top of the boards; a removed
/// one shrinks away and fades. `wide` is the card's width before zoom.
#[allow(clippy::too_many_arguments)]
fn gone_view<'a>(
    app: &App,
    card: u64,
    title: String,
    t: f32,
    how: Left,
    tint: Color,
    height: f32,
    wide: f32,
) -> El<'a> {
    // An ended card first shows its outcome in its place, then leaves.
    let outcome = match how {
        Left::Ended(outcome) => Some(outcome),
        _ => None,
    };
    let shown = match outcome {
        // Success has its own celebration, drawn on top.
        Some(outcome) if outcome != Outcome::Success => (t / how.hold() * 1.6).min(1.0),
        _ => 0.0,
    };
    let t = (t - how.hold()).max(0.0);
    let k = if how == Left::Shipped {
        0.0
    } else {
        (t / SHRINK).min(1.0)
    };
    let k = k * k * (3.0 - 2.0 * k);
    let fade = match how {
        Left::Moved | Left::Ended(_) if t < SHRINK => 1.0,
        Left::Moved | Left::Ended(_) => 0.0,
        Left::Removed => (1.0 - (t - SHRINK) / 0.3).clamp(0.0, 1.0),
        // The celebration is drawn on top; the place only stays open.
        Left::Shipped => 0.0,
    };
    if matches!(how, Left::Moved | Left::Ended(_)) {
        if fade == 0.0 {
            // Keep only the gap. Even colour emoji must leave with the title.
            return Space::new().width(Fill).height(z(height)).into();
        }
        // It keeps the look of a card and folds up to one line of title at
        // the top of its place, where the flying card takes over (#471).
        let title = flying_title(app, card, wide).map_or(title, |cut| cut.to_string());
        let outline = match outcome {
            Some(outcome) => mix(TASK_LINE, outcome_color(outcome), 0.6 * shown),
            None => TASK_LINE,
        };
        let fill = match outcome {
            Some(outcome) => mix(crate::style::TASK, outcome_color(outcome), 0.28 * shown),
            None => crate::style::TASK,
        };
        let tall = height + (map::FLY_H - height) * k;
        let shape = container(
            text(title)
                .size(z(text_size::BODY))
                .font(semibold())
                .color(TEXT.scale_alpha(1.0 - 0.4 * shown))
                .wrapping(text::Wrapping::None),
        )
        .width(Fill)
        .height(Length::Fixed(z(tall)))
        .padding(iced::Padding {
            top: z(sp::S12),
            right: z(sp::S12),
            bottom: 0.0,
            left: z(sp::S12 + (map::FLY_TEXT_X - sp::S12) * k),
        })
        .clip(true)
        .style(panel(fill, outline, radius::LG));
        return container(shape)
            .width(Fill)
            .height(Length::Fixed(z(height)))
            .clip(true)
            .into();
    }
    let tint = match outcome {
        Some(outcome) => mix(tint, outcome_color(outcome), shown.max(k)),
        None if how == Left::Shipped => GREEN,
        None => tint,
    };
    let wide = z(wide);
    let shape = container(
        text(title)
            .size(z(text_size::BODY))
            .font(bold())
            .color(TEXT.scale_alpha((1.0 - k * 2.5).max(0.0) * (1.0 - 0.4 * shown)))
            .wrapping(text::Wrapping::None),
    )
    .width(Fill)
    .height(Fill)
    .padding(z(sp::S12) * (1.0 - k))
    .clip(true)
    .style(panel(
        mix(
            mix(crate::style::TASK, tint, 0.28 * shown),
            mix(tint, LIGHT, 0.5),
            k,
        )
        .scale_alpha(fade),
        tint.scale_alpha(fade),
        radius::LG - radius::SM * k,
    ));
    container(shape)
        .width(Fill)
        .height(Length::Fixed(z(height)))
        .padding([
            ((z(height) / 2.0 - z(6.0)) * k).max(0.0),
            ((wide / 2.0 - z(6.0)) * k).max(0.0),
        ])
        .clip(true)
        .into()
}

/// The board without the map: one plain column per lane across the whole
/// window, holding the cards of every repo that is shown. A card that
/// changes lane still shrinks into a spark and flies to its new place.
fn plain_board<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    iced::widget::responsive(move |size| {
        let repos = shown_repos(app, project);
        // Widths before zoom; one pixel between lanes is a line.
        let room = size.width / z(1.0);
        let (shown, total) = columns::lanes(app, project, &repos, room, room, None);
        let scrolls = total > room + 0.5;
        // All lanes side by side: the window, or more when they do not fit.
        // Always a fixed width: "fill" has no meaning inside a view that
        // scrolls sideways.
        let wide = if scrolls { z(total) } else { size.width };
        let whole = shown.iter().all(|l| l.grow >= 1.0);
        let slides = columns::slides(app, &shown);
        let board_empty = !project.cards.iter().any(|c| repos.contains(&c.repo));
        let first_open = shown.iter().find(|l| !l.folded).map(|l| l.column.id);
        // One board for several repos: the first task is for the project.
        let repo_name = match repos.as_slice() {
            [one] => project.repos.get(*one).map(|r| r.name.as_str()),
            _ => None,
        };
        let mut lanes = Row::new().width(wide).height(Fill);
        for (place, (lane, slide)) in shown.iter().zip(slides).enumerate() {
            let setup = lane.column;
            let tint = column_color(setup.kind);
            let items = plain_items(app, project, &repos, setup.id);
            let cards_here = crate::stage::in_column(project, &repos, setup.id);
            let flash = repos
                .iter()
                .map(|&repo| app.lane_flash(repo, setup.id))
                .fold(0.0, f32::max);
            if place > 0 {
                lanes = lanes.push(vline());
            }
            if lane.folded {
                let strip = columns::strip(lane, cards_here, flash);
                lanes = lanes.push(columns::frame(app, strip, lane, slide));
                continue;
            }
            let head = head(app, lane, cards_here, flash, LANE_HEAD, (false, false));
            let mut list = Column::new().spacing(z(sp::S10)).padding(z(sp::S12));
            if items.is_empty() {
                let first = first_open == Some(setup.id);
                list = list.push(
                    container(empty::lane(
                        &setup.meaning,
                        setup.kind,
                        board_empty,
                        first,
                        repo_name,
                    ))
                    .center_x(Fill)
                    .padding([z(sp::S28), z(sp::S8)]),
                );
            }
            for (id, item) in items {
                let height = item_height(app, id, &item);
                list = match item {
                    Item::Card(card) => list.push(card_view(app, project, card)),
                    Item::Older(older, open) => list.push(older_button(setup.id, older, open)),
                    Item::Archive(count, open) => list.push(archive_button(setup.id, count, open)),
                    Item::Search => list.push(archive_search(app)),
                    Item::Past(card) => list.push(card_view(app, project, card)),
                    // A merged card has no celebration here: it shrinks
                    // away in green.
                    Item::Gone(title, t, Left::Shipped) => list.push(gone_view(
                        app,
                        id,
                        title,
                        t,
                        Left::Removed,
                        GREEN,
                        height,
                        lane.width - 2.0 * sp::S12,
                    )),
                    Item::Gone(title, t, how) => list.push(gone_view(
                        app,
                        id,
                        title,
                        t,
                        how,
                        tint,
                        height,
                        lane.width - 2.0 * sp::S12,
                    )),
                };
            }
            let cards = lane_scroll(app, list, None, setup.id);
            let content = column![head, hline(), cards]
                .width(if scrolls || !whole {
                    Length::Fixed(z(lane.width))
                } else {
                    Fill
                })
                .height(Fill);
            lanes = lanes.push(columns::frame(app, content.into(), lane, slide));
        }
        app.board_max_x.set((wide - size.width).max(0.0));
        let height = (size.height - columns::SUMMARY_H).max(0.0);
        let view = board_view(app, iced::Size::new(size.width, height), iced::Vector::ZERO);
        // Where a card sits in this layout, measured before zoom.
        // `top_only`: only its top line must be in view, as for a flying card.
        let slot = |column: u64, card: u64, top_only: bool| -> Option<iced::Rectangle> {
            let lane = shown.iter().find(|l| l.column.id == column && !l.folded)?;
            let items = plain_items(app, project, &repos, column);
            let index = items.iter().position(|(id, _)| *id == card)?;
            let above: f32 = items[..index]
                .iter()
                .map(|(id, item)| item_height(app, *id, item) + sp::S10)
                .sum();
            let top = LANE_HEAD + sp::HAIR / z(1.0);
            let y = top + sp::S12 + above - app.lane_offset(None, column);
            let height = project
                .cards
                .iter()
                .find(|c| c.id == card)
                .map_or(CARD_H, card_h);
            let slot = iced::Rectangle {
                x: lane.x + sp::S12,
                y,
                width: lane.width - 2.0 * sp::S12,
                height,
            };
            visible_slot(slot, top, view.height, top_only.then_some(view))
        };
        let mut flying = Vec::new();
        for (repo, from, to, card, flight, how) in app.hops() {
            if !repos.contains(&repo) {
                continue;
            }
            let (Some(start), Some(end)) = (slot(from, card, true), slot(to, card, true)) else {
                continue;
            };
            flying.extend(hop(app, project, card, start, end, to, how, flight));
        }
        let mut cheers = Vec::new();
        for (repo, from, card, start, end) in app.cheers() {
            // A merged card has no celebration here, an ended one has.
            let ended = project
                .cards
                .iter()
                .any(|c| c.id == card && c.marks.ended.is_some());
            if let Some(slot) = slot(from, card, false).filter(|_| ended && repos.contains(&repo)) {
                // The place it left is one plain card tall.
                let slot = iced::Rectangle {
                    height: slot.height.min(CARD_H),
                    ..slot
                };
                cheers.push(Cheer {
                    slot,
                    start,
                    end,
                    lead: slot.center(),
                });
            }
        }
        let cards = if cheers.is_empty() {
            Vec::new()
        } else {
            let top = LANE_HEAD + sp::HAIR / z(1.0);
            let lanes = shown.iter().filter(|l| !l.folded);
            lanes
                .flat_map(|lane| {
                    let column = lane.column.id;
                    item_boxes(
                        app,
                        &plain_items(app, project, &repos, column),
                        (lane.x + sp::S12, lane.width - 2.0 * sp::S12),
                        top + sp::S12 - app.lane_offset(None, column),
                        (top, view.height),
                    )
                })
                .collect()
        };
        let effects = canvas(Sparks {
            sparks: Vec::new(),
            hops: flying,
            cheers,
            cards,
            zoom: z(1.0),
            live: app.live(),
        })
        .width(Fill)
        .height(Fill);
        let content = stack![lanes, effects].width(wide).height(Fill);
        let boards = scrollable(edge_fades(app, content.into()))
            .id(BOARD)
            .on_scroll(|view| Message::BoardScrolled(view.absolute_offset()))
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new()
                    .width(sp::S4)
                    .scroller_width(sp::S4),
            ))
            .width(Fill)
            .height(Fill);
        let boards = quiet_board(app, boards);
        let spans = columns::spans(&shown, &[0.0]);
        columns::around(
            app,
            project,
            &repos,
            &shown,
            spans,
            size.width,
            boards.into(),
        )
    })
    .into()
}

/// One line with an icon, used on cards and in the popup.
fn fact<'a>(which: Icon, label: String, color: Color) -> El<'a> {
    row![
        icon(which, icon_size::SM, color),
        text(label).size(text_size::CAPTION).color(color)
    ]
    .spacing(sp::S6)
    .align_y(Center)
    .into()
}

fn spinner<'a>(app: &App, color: Color) -> El<'a> {
    let live = app.live();
    let ring = canvas(Spinner { color, live })
        .width(icon_size::SM)
        .height(icon_size::SM);
    crate::ambient::animate(ring, live)
}

/// The words on a model chip. A long unknown id is cut, so the chip stays on
/// its card; the hover shows it whole.
fn chip_label(spec: &ModelSpec) -> String {
    let name = words::model(spec);
    let mut label = cut_title(&name, 24).into_owned();
    if !spec.effort.is_empty() {
        label = format!("{label} · {}", spec.effort);
    }
    label
}

/// A model as shown everywhere: its tool's mark and its short name. The
/// full name is on hover.
fn model_chip<'a>(spec: &ModelSpec, size: f32) -> El<'a> {
    let name = text(chip_label(spec))
        .size(size)
        .color(TEXT)
        .wrapping(text::Wrapping::None);
    let chip = row![provider_mark(spec.provider, size * mark::CHIP), name]
        .spacing(size * mark::GAP)
        .align_y(Center);
    tip(chip, words::full_model(spec))
}

/// A small boxed chip with the model an agent runs on, for cards.
fn model_tag<'a>(agent: Option<&Agent>) -> El<'a> {
    let Some(agent) = agent else {
        return Space::new().width(z(0.0)).height(z(0.0)).into();
    };
    let chip = container(model_chip(&agent.spec, z(SMALL))).padding([z(sp::S2), z(sp::S8)]);
    // The fixed-height card leaves too little room for an outline around
    // the full Blossom file. Keep the row height and leave its margin bare.
    if brand(agent.spec.provider) == Brand::OpenAi {
        return chip.into();
    }
    let tint = tool_color(Some(agent));
    chip.style(panel(
        tint.scale_alpha(alpha::TINT),
        tint.scale_alpha(alpha::FILL),
        radius::SM,
    ))
    .into()
}

/// The colour of the tool an agent runs on.
fn tool_color(agent: Option<&Agent>) -> Color {
    agent.map_or(MUTED, |a| provider_color(a.spec.provider))
}

/// Time, turns and tokens of a task, in one small line. Empty for a task
/// from before they were counted, so every card keeps the same height.
fn metrics_line<'a>(card: &Card) -> El<'a> {
    let line = if card.metrics.measured() {
        card.metrics.line(crate::model::now())
    } else {
        String::new()
    };
    container(fit::line(line, z(SMALL), iced::Font::DEFAULT, MUTED))
        .height(z(14.0))
        .width(Fill)
        .clip(true)
        .into()
}

/// The numbers of every measured task, newest first, and their sum.
fn metrics_table<'a>(project: &'a Project) -> El<'a> {
    let now = crate::model::now();
    let line = |name: String, m: &Metrics, strong: bool| {
        let cell = |value: String, width: f32| {
            let cell = text(value)
                .size(text_size::CAPTION)
                .wrapping(text::Wrapping::None)
                .color(if strong { TEXT } else { MUTED });
            container(cell).width(width)
        };
        row![
            container(
                text(name)
                    .size(text_size::CAPTION)
                    .wrapping(text::Wrapping::None)
            )
            .width(Fill)
            .clip(true),
            cell(metrics::span(m.total_time()), 60.0),
            cell(metrics::span(m.working), 60.0),
            cell(metrics::span(m.message), 60.0),
            cell(metrics::span(m.review), 60.0),
            cell(metrics::span(m.checks), 60.0),
            cell(m.turns.to_string(), 52.0),
            cell(m.token_text(), 64.0),
        ]
        .spacing(sp::S8)
    };
    let mut cards: Vec<&Card> = project
        .cards
        .iter()
        .filter(|c| c.metrics.measured())
        .collect();
    if cards.is_empty() {
        return text("No task has been measured yet. New tasks show up here.")
            .size(text_size::CAPTION)
            .color(MUTED)
            .into();
    }
    cards.sort_by_key(|c| std::cmp::Reverse(c.id));
    let head =
        |value: &'a str, width: f32| container(text(value).size(SMALL).color(MUTED)).width(width);
    let mut table = column![
        row![
            container(text("Task").size(SMALL).color(MUTED)).width(Fill),
            head("Total", 60.0),
            head("Working", 60.0),
            head("Message", 60.0),
            head("Review", 60.0),
            head("Checks", 60.0),
            head("Replies", 52.0),
            head("Tokens", 64.0),
        ]
        .spacing(sp::S8),
        hline(),
    ]
    .spacing(sp::S8);
    let all: Vec<Metrics> = cards.iter().map(|c| c.metrics.at(now)).collect();
    for (card, m) in cards.iter().zip(&all) {
        table = table.push(line(card.title.clone(), m, false));
    }
    table
        .push(hline())
        .push(line("All tasks".to_owned(), &metrics::sum(&all), true))
        .into()
}

fn card_view<'a>(app: &'a App, project: &'a Project, item: &'a Card) -> El<'a> {
    let accent = column_color(item.kind);
    let state = status::of_card(project, item);
    let working = item.kind == Lane::Working && matches!(state, Status::Working { .. });
    let tool = tool_color(project.agent(item.worker));
    let avatar = container(icon(Icon::Cpu, z(icon_size::MD), tool))
        .center_x(z(sp::S28))
        .center_y(z(sp::S28))
        .style(wash(tool, alpha::TINT, radius::MD));
    let mut head = Row::new().spacing(z(sp::S10));
    if let Some(chosen) = item.design.accent {
        let color = accent_color(chosen);
        head = head.push(
            container(Space::new())
                .width(z(4.0))
                .height(Fill)
                .style(panel(color, color, radius::XS)),
        );
    }
    head = head.push(avatar);
    let title = if item.design.emoji.is_empty() {
        item.title.clone()
    } else {
        format!("{} {}", item.design.emoji, item.title)
    };
    // At most two whole lines, the second ending in "…" if it goes on.
    head = head.push(fit::lines(
        title,
        z(text_size::BODY),
        semibold(),
        TEXT,
        2,
        Length::Shrink,
    ));
    let top = column![
        // Room for two lines of title, so every card is the same height.
        container(head).height(z(CARD_TITLE_H)).clip(true),
        // The branch on the left; the model doing the work on the right.
        row![
            container(
                row![
                    icon(Icon::Branch, z(icon_size::SM), MUTED),
                    fitted_line(item.branch.clone(), z(SMALL), iced::Font::DEFAULT, MUTED)
                ]
                .spacing(z(sp::S6))
                .align_y(Center)
            )
            .width(Fill)
            .clip(true),
            model_tag(project.agent(item.worker)),
        ]
        .spacing(z(sp::S8))
        .align_y(Center),
        metrics_line(item),
    ]
    .spacing(z(sp::S10));
    // The pull request and the issue sit in the bottom line.
    let mut numbers = Row::new().spacing(z(sp::S8)).align_y(Center);
    if let Some(pr) = &item.pr {
        numbers = numbers.push(
            row![
                icon(Icon::PullRequest, z(icon_size::SM), accent),
                text(format!("#{}", pr.number))
                    .size(z(text_size::CAPTION))
                    .font(bold())
            ]
            .spacing(z(sp::S4))
            .align_y(Center),
        );
    }
    if let Some(issue) = item.issue {
        // A sub-issue names its parent: `#12 of #5`. The issues read last
        // are of the open project only.
        let read = app
            .project()
            .is_some_and(|open| open.key == project.key)
            .then(|| app.issues.get(&item.repo).map(Vec::as_slice))
            .flatten();
        numbers = numbers.push(
            row![
                icon(Icon::Alert, z(icon_size::SM), MUTED),
                text(crate::tracker::issue_line(read, issue))
                    .size(z(text_size::CAPTION))
                    .color(MUTED)
            ]
            .spacing(z(sp::S4))
            .align_y(Center),
        );
    }

    // Who has the ball? A spinner means the agents are still on it, so the
    // user knows nobody is waiting for them.
    let ready = item.kind == Lane::Ready;
    let current_review = item
        .pr
        .as_ref()
        .is_some_and(|pr| item.review.pr == pr.number);
    let reviewing = current_review && item.review.running;
    // A problem waits for someone: it is said once, in orange with a
    // warning sign, and nothing spins.
    let problem = state.is_problem();
    let label: String = if problem {
        state.text(offset())
    } else if reviewing || ready && current_review && !item.review.word().is_empty() {
        // The app's review of the pull request, in a word.
        item.review.word().to_owned()
    } else if matches!(state, Status::Working { .. }) {
        // A running worker's stage ("Testing", "CI 2/3 passed"); the live
        // line above says what it does right now, so it is not said twice.
        let live = live_words(project, item, crate::model::now());
        project
            .agent(item.worker)
            .filter(|a| a.busy)
            .and_then(|a| crate::stage::word(a.stage, item))
            .or_else(|| live.map(|_| words::WORKING.to_owned()))
            // Short enough for a card, with the time that matters.
            .unwrap_or_else(|| state.card_text(offset()))
    } else {
        item.label.clone()
    };
    let mut foot = Row::new().spacing(z(sp::S8)).align_y(Center);
    let ended = item.marks.ended.as_ref();
    if let Some(ended) = ended {
        foot = foot.push(outcome_badge(ended.outcome));
    }
    let spinning = spins(&state, item.kind, reviewing);
    if problem {
        foot = foot.push(icon(Icon::Alert, z(icon_size::SM), status_color(&state)));
    }
    if spinning {
        foot = foot.push(
            canvas(Spinner {
                color: accent,
                live: app.live(),
            })
            .width(z(icon_size::SM))
            .height(z(icon_size::SM)),
        );
    }
    // Grey for waiting on an agent; otherwise the column's color.
    let label_color = match state.attention() {
        Some(_) => status_color(&state),
        None => accent,
    };
    foot = foot.push(fit::line(
        label,
        z(text_size::CAPTION),
        iced::Font::DEFAULT,
        label_color,
    ));
    foot = foot.push(numbers);
    if item.kind == Lane::Ready && item.pr.is_some() {
        foot = foot.push(
            button({
                let ink = if reviewing { MUTED } else { INK };
                row![
                    icon(Icon::Merge, z(icon_size::SM), ink),
                    text("Merge")
                        .size(z(text_size::CAPTION))
                        .font(bold())
                        .wrapping(text::Wrapping::None)
                ]
                .spacing(z(sp::S6))
                .align_y(Center)
            })
            .padding([z(sp::S4), z(sp::S10)])
            .style(move |theme, status| {
                if reviewing {
                    ghost(true)(theme, status)
                } else {
                    solid(GREEN)(theme, status)
                }
            })
            .on_press(Message::Merge(item.id)),
        );
    } else if item.pr.is_none() && item.issue.is_none() && ended.is_none() {
        // Room for the time only when there are no numbers to show.
        foot = foot.push(
            text(ago(item.updated))
                .size(z(text_size::CAPTION))
                .color(MUTED)
                .wrapping(text::Wrapping::None),
        );
    }
    // A question, a problem or a stop says why, with buttons to act on the spot.
    let waiting_on_you = project.agent(item.worker).filter(|_| {
        let stuck = matches!(
            state.attention(),
            Some(Attention::NeedsYou | Attention::Problem)
        ) || state == Status::StoppedByUser;
        stuck && !item.is_over()
    });
    let (top, foot) = match waiting_on_you {
        None => (top, foot),
        Some(agent) => {
            let sentence = match &state {
                Status::NeedsAnswer { question, .. } => {
                    format!("Needs you: {}", question.lines().next().unwrap_or_default())
                }
                other => other.text(offset()),
            };
            let tint = status_color(&state);
            // Icon buttons in the same look as Allow and Deny.
            let tool = |which: Icon, message: Message| {
                button(icon(which, z(icon_size::SM), BLUE))
                    .padding([z(sp::S4), z(sp::S10)])
                    .style(soft(BLUE))
                    .on_press(message)
            };
            let reply = |label: &'a str, tint: Color, message: Message| {
                button(
                    text(label)
                        .size(z(text_size::CAPTION))
                        .font(semibold())
                        .wrapping(text::Wrapping::None),
                )
                .padding([z(sp::S4), z(sp::S10)])
                .style(soft(tint))
                .on_press(message)
            };
            let top = column![
                container(
                    row![
                        icon(Icon::Alert, z(icon_size::MD), tint),
                        fit::lines(
                            item.title.clone(),
                            z(text_size::BODY),
                            semibold(),
                            TEXT,
                            2,
                            Length::Shrink,
                        )
                    ]
                    .spacing(z(sp::S8))
                )
                .max_height(z(CARD_TITLE_H))
                .clip(true),
                // A one-line title leaves room for another line of the
                // question. Only whole lines show; the last ends in "…".
                fit::lines(
                    sentence,
                    z(text_size::CAPTION),
                    iced::Font::DEFAULT,
                    tint,
                    usize::MAX,
                    Fill,
                ),
                metrics_line(item),
            ]
            .spacing(z(sp::S4));
            let mut foot = Row::new().spacing(z(sp::S6)).align_y(Center);
            // Only a real, open yes/no question gets bare buttons.
            let yes_no = question::pending(agent)
                .filter(|(_, open)| {
                    matches!(state, Status::NeedsAnswer { yes_no: true, .. })
                        && open.options.is_empty()
                })
                .map(|(_, open)| open.id);
            foot = match &state {
                Status::NeedsAnswer { .. } => match yes_no {
                    Some(id) => foot
                        .push(reply("Allow", GREEN, Message::Choose(agent.id, id, 0)))
                        .push(reply("Deny", RED, Message::Choose(agent.id, id, 1))),
                    None => foot.push(reply("Reply", BLUE, Message::ChatWith(agent.id))),
                },
                Status::Paused { .. } => {
                    foot.push(reply("Retry now", BLUE, Message::Retry(agent.id)))
                }
                _ => foot.push(reply("Retry", BLUE, Message::Retry(agent.id))),
            };
            // Icons only, so all four fit on a narrow card.
            let foot = foot
                .push(space::horizontal())
                .push(tool(Icon::Open, Message::OpenCard(item.id)))
                .push(tool(Icon::Chat, Message::ChatWith(agent.id)));
            (top, foot)
        }
    };
    let mut body = column![container(top).padding(z(sp::S12)).height(Fill).clip(true)];
    if !item.design.status_line.is_empty() {
        let line = one_line(item.design.status_line.clone(), SMALL, MUTED);
        body = body.push(container(line).padding([0.0, z(sp::S12)]).height(z(LINE_H)));
    }
    if !item.design.steps.is_empty() {
        body = body.push(steps_line(app, item, accent));
    }
    if parts_h(item) > 0.0 {
        body = body.push(parts_view(item));
    }
    if !item.is_over() {
        body = body.push(life_line(project, item, problem));
    }
    // No line above the actions: the space sets them apart, so the card
    // stays one calm box. The hairline keeps the card's height.
    let body = body.push(Space::new().height(z(sp::HAIR))).push(
        container(foot)
            .padding([z(sp::S4), z(sp::S12)])
            .height(z(sp::S36))
            .align_y(Center),
    );

    // Drive the whole card, even when its spinner is below the fold.
    let pulse = (working && app.live()).then_some(item.id as f32);
    let reveal = app.reveal(item.id);
    let glow = app.glow(item.id) * reveal;
    let body = crate::ambient::animate(body, spinning && app.live());
    let face = button(body)
        .width(Fill)
        .height(z(card_h(item)))
        .padding(z(0.0))
        .style(card(
            item.kind,
            app.selected == Some(item.worker),
            glow,
            pulse,
        ))
        .on_press(Message::OpenCard(item.id));
    // A new card, or one that changed column, opens up in its place.
    let open = opened(app, item.id);
    if open < 1.0 {
        container(face)
            .height(Length::Fixed(z(open * card_h(item))))
            .clip(true)
            .into()
    } else {
        face.into()
    }
}

/// Does a card's foot spin? Only while agents are on it: a problem or a
/// question waits for someone, so it never looks like work going on.
pub(crate) fn spins(state: &Status, lane: Lane, reviewing: bool) -> bool {
    if matches!(
        state.attention(),
        Some(Attention::NeedsYou | Attention::Problem)
    ) {
        return false;
    }
    let working = lane == Lane::Working && matches!(state, Status::Working { .. });
    working || reviewing || lane == Lane::InReview
}

/// "Success", "Cancelled" or "Failed" on an ended card.
fn outcome_badge<'a>(outcome: Outcome) -> El<'a> {
    let tint = outcome_color(outcome);
    container(
        text(outcome.word())
            .size(z(text_size::CAPTION))
            .font(bold())
            .color(tint)
            .wrapping(text::Wrapping::None),
    )
    .padding([z(sp::HAIR), z(sp::S6)])
    .style(wash(tint, alpha::TINT, radius::SM))
    .into()
}

// ----------------------------------------------------------- card popup

/// Keep the existing limits on long messages without splitting a word or emoji.
fn popup_excerpt(source: &str, limit: usize) -> String {
    fit::ellipsize(source, |s| s.chars().count() <= limit)
}

/// One row of the card popup: what it is, its value, and what a click does.
fn link_row<'a>(
    which: Icon,
    label: &'a str,
    value: String,
    tint: Color,
    action: Option<Message>,
    copy: bool,
) -> El<'a> {
    let mut line = row![
        icon(which, icon_size::SM, MUTED),
        text(label).size(text_size::CAPTION).color(MUTED).width(92),
    ]
    .spacing(sp::S10)
    .align_y(Center);
    if copy {
        // Reserve room for Copy even when a long branch fills the row.
        line = line
            .push(fit::line(
                value.clone(),
                text_size::LABEL,
                iced::Font::DEFAULT,
                tint,
            ))
            .push(
                button(icon(Icon::Copy, icon_size::XS, MUTED))
                    .padding(sp::CHIP)
                    .style(nav(false))
                    .on_press(Message::Copy(value)),
            );
    } else {
        line = line.push(text(value).size(text_size::LABEL).color(tint).width(Fill));
    }
    match action {
        // The whole row is the link: it lights up under the pointer, Tab
        // reaches it and Enter opens it.
        Some(message) => button(line)
            .id(format!("detail:{label}"))
            .width(Fill)
            .padding([sp::S8, sp::S10])
            .style(nav(false))
            .on_press(message)
            .into(),
        None => container(line)
            .width(Fill)
            .padding([sp::S8, sp::S10])
            .into(),
    }
}

/// The next thing to do about a card.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Next {
    Retry,
    Answer,
    Merge,
    /// Nothing to do; the chat is there if the user wants it.
    Chat,
}

/// The top of a card's popup: the badge and the status box under it. Both
/// come from `stage::shown`, the column the board draws the card in, so the
/// badge names that column, and the badge and the box share its colour.
struct Summary {
    badge: String,
    kind: Lane,
    sentence: String,
    next: Next,
}

fn summary(project: &Project, item: &Card) -> Summary {
    let worker = project.agent(item.worker);
    let kind = crate::stage::shown_kind(project, item);
    let state = status::of_card(project, item);
    let (sentence, next) = verdict(item, &state, kind, worker, offset());
    Summary {
        badge: crate::stage::shown(project, item).map_or_else(String::new, |at| at.name.clone()),
        kind,
        sentence,
        next,
    }
}

/// One plain sentence about a card, trouble first, and the next step. `kind`
/// is the kind of the column the card is drawn in: what the sentence says
/// never contradicts it ("You can merge it" only in a ready column, "nothing
/// for you to do" never in one that needs you).
fn verdict(
    item: &Card,
    state: &Status,
    kind: Lane,
    worker: Option<&Agent>,
    offset: i64,
) -> (String, Next) {
    let has_worker = worker.is_some();
    let say = |words: &str, next| (words.to_owned(), next);
    if item.closed {
        return say(words::CLOSED_RETRY, Next::Retry);
    }
    if item.merged {
        return say("Merged. Nothing for you to do.", Next::Chat);
    }
    // What is wrong with the pull request counts even while someone works.
    let open = item.pr.as_ref().filter(|pr| pr.state == "OPEN");
    let trouble = open.and_then(|pr| {
        if pr.checks_failed > 0 {
            Some("A check failed on the pull request.")
        } else if pr.review == "CHANGES_REQUESTED" {
            Some("The reviewer asked for changes.")
        } else if pr.mergeable == "CONFLICTING" {
            Some("The pull request has a merge conflict.")
        } else {
            None
        }
    });
    // What only the state knows comes first: a question, a failure, a stop.
    match state {
        Status::NeedsAnswer { question, .. } => {
            let cut = popup_excerpt(question, 200);
            return (format!("The worker asks: {cut}"), Next::Answer);
        }
        Status::Failed(why) | Status::StoppedEarly(why) => {
            let why = why.trim_end_matches('.');
            return if has_worker {
                (format!("{why}. Press Retry to try again."), Next::Retry)
            } else {
                (format!("{why}."), Next::Chat)
            };
        }
        Status::Paused { .. } => {
            return (
                format!("{}. Nothing for you to do.", state.text(offset)),
                Next::Chat,
            );
        }
        Status::Lost { boss } => {
            return (
                if boss.is_empty() {
                    "It did not answer its reminders. Write to it to wake it.".to_owned()
                } else {
                    format!(
                        "It did not answer its reminders. {}. Nothing for you to do.",
                        words::acts_next(boss)
                    )
                },
                Next::Chat,
            );
        }
        Status::LostToUser => {
            return say(
                "It did not answer its reminders, and nobody else acted. Write to it to wake it, or take the task over.",
                Next::Chat,
            );
        }
        Status::StoppedByUser => {
            return say(
                "You stopped it before it finished. Press Retry to try again.",
                if has_worker { Next::Retry } else { Next::Chat },
            );
        }
        Status::Ended(_) => return (item.label.clone(), Next::Chat),
        _ => {}
    }
    // The rest says what the card's column says.
    let busy = |step: &str| match trouble {
        Some(trouble) => format!("{trouble} The worker is busy ({step}), nothing for you to do."),
        None => format!("The worker is busy: {step}. Nothing for you to do."),
    };
    // A lead can place a card in Ready while the worker is still changing
    // the branch, or while checks or a review are pending. Placement alone
    // is never permission to offer Merge.
    let ready = match state {
        Status::Done { ready } => *ready,
        Status::Working { .. } => worker.is_some_and(|agent| {
            agent.busy && crate::stage::column(agent.stage, item) == Some(Lane::Ready)
        }),
        _ => false,
    };
    let reviewing = open.is_some_and(|pr| item.review.pr == pr.number && item.review.running);
    match (kind, state) {
        (Lane::NeedsYou, _) => {
            let why = trouble.unwrap_or("It waits for you.");
            if has_worker {
                (
                    format!("{why} Chat with the worker to decide what happens next."),
                    Next::Chat,
                )
            } else {
                say(why, Next::Chat)
            }
        }
        (Lane::Ready, _) if let Some(trouble) = trouble => (
            format!("{trouble} Merge it only once that is fixed."),
            Next::Chat,
        ),
        (Lane::Ready, _) if ready && let Some(pr) = open => {
            if pr.checks_total == 0 {
                say("Review passed. You can merge it.", Next::Merge)
            } else {
                say("All checks passed. You can merge it.", Next::Merge)
            }
        }
        (Lane::Shipped, _) => say("Finished. Nothing for you to do.", Next::Chat),
        (_, Status::ChecksRunning { passed, total }) => (
            format!("Checks are running: {passed} of {total} passed. Nothing for you to do yet."),
            Next::Chat,
        ),
        (_, Status::WaitingForReview) => say(
            "Waiting for a review. Nothing for you to do yet.",
            Next::Chat,
        ),
        (_, Status::WaitingFor { name, .. }) => (
            format!("Waiting for {}. Nothing for you to do.", words::agent(name)),
            Next::Chat,
        ),
        (Lane::InReview | Lane::Ready, Status::Working { .. }) if reviewing => say(
            "Waiting for a review. Nothing for you to do yet.",
            Next::Chat,
        ),
        // Being checked: the same words as the card's foot.
        (Lane::InReview, Status::Working { step, .. }) => {
            match worker
                .filter(|agent| agent.busy)
                .and_then(|agent| crate::stage::word(agent.stage, item))
            {
                Some(word) => (format!("{word}. Nothing for you to do yet."), Next::Chat),
                None => (busy(step), Next::Chat),
            }
        }
        (_, Status::Working { step, .. }) => (busy(step), Next::Chat),
        (Lane::InReview, _) => match trouble {
            Some(trouble) => (
                format!("{trouble} The worker is on it; nothing for you to do yet."),
                Next::Chat,
            ),
            None if open
                .is_some_and(|pr| pr.checks_total > 0 && pr.checks_passed == pr.checks_total) =>
            {
                say(
                    "The checks passed, but it is not ready to merge yet. Nothing for you to do yet.",
                    Next::Chat,
                )
            }
            None => say("Being checked. Nothing for you to do yet.", Next::Chat),
        },
        (_, Status::Done { .. }) => say("Finished. Nothing for you to do.", Next::Chat),
        _ => say("Nothing is running right now.", Next::Chat),
    }
}

/// The details of one card, on top of everything. `progress` goes from 0 to
/// 1 while it slides in. `github` is the repo's `owner/name` there, which
/// turns the rows into links.
fn card_popup<'a>(
    project: &'a Project,
    thread_open: bool,
    item: &'a Card,
    progress: f32,
    bar: f32,
    github: Option<&str>,
    talk: &'a [(String, String)],
    cancel_ask: Option<u64>,
    remove_ask: Option<u64>,
) -> El<'a> {
    // The badge and the status box: one answer, one colour.
    let top = summary(project, item);
    let accent = column_color(top.kind);
    let worker = project.agent(item.worker);
    let repo = project
        .repos
        .get(item.repo)
        .map(|r| r.name.clone())
        .unwrap_or_default();
    let page =
        |path: String| github.map(|name| Message::Open(format!("https://github.com/{name}{path}")));

    let mut pills = Row::new()
        .spacing(sp::S8)
        .align_y(Center)
        .push(pill(top.badge.clone(), accent));
    if let Some(ended) = &item.marks.ended {
        pills = pills.push(pill(
            ended.outcome.word().to_owned(),
            outcome_color(ended.outcome),
        ));
    }
    let head = row![
        column![
            pills,
            text(if item.design.emoji.is_empty() {
                item.title.clone()
            } else {
                format!("{} {}", item.design.emoji, item.title)
            })
            .size(text_size::HEADING)
            .font(bold()),
        ]
        .spacing(sp::S10)
        .width(Fill),
        icon_button(Icon::Close, Message::ClosePopup),
    ]
    .spacing(sp::S12);

    let mut facts = Column::new().spacing(sp::HAIR);
    match &item.pr {
        Some(pr) => {
            let review = match pr.review.as_str() {
                "APPROVED" => "approved",
                "CHANGES_REQUESTED" => "changes requested",
                "REVIEW_REQUIRED" => "waiting for review",
                _ => "no review needed",
            };
            let failed = if pr.checks_failed > 0 {
                format!("  ·  {} failed", pr.checks_failed)
            } else {
                String::new()
            };
            facts = facts
                .push(link_row(
                    Icon::PullRequest,
                    "Pull request",
                    format!("#{}  ·  {review}", pr.number),
                    TEXT,
                    page(format!("/pull/{}", pr.number)),
                    false,
                ))
                .push(link_row(
                    Icon::CheckCircle,
                    "Checks",
                    format!("{} of {} passed{failed}", pr.checks_passed, pr.checks_total),
                    if pr.checks_failed > 0 { RED } else { TEXT },
                    page(format!("/pull/{}/checks", pr.number)),
                    false,
                ));
        }
        None => {
            facts = facts.push(link_row(
                Icon::PullRequest,
                "Pull request",
                "Not opened yet".to_owned(),
                MUTED,
                None,
                false,
            ));
        }
    }
    facts = facts.push(link_row(
        Icon::Folder,
        "Repo",
        github.map(str::to_owned).unwrap_or(repo),
        TEXT,
        page(String::new()),
        false,
    ));
    facts = facts.push(link_row(
        Icon::Branch,
        "Branch",
        item.branch.clone(),
        TEXT,
        page(format!("/tree/{}", item.branch)),
        true,
    ));
    if let Some(issue) = item.issue {
        facts = facts.push(link_row(
            Icon::Alert,
            "Issue",
            format!("#{issue}"),
            TEXT,
            page(format!("/issues/{issue}")),
            false,
        ));
    }
    if let Some(agent) = worker {
        facts = facts.push(link_row(
            Icon::Cpu,
            "Worker",
            format!(
                "{}  ·  {}",
                words::agent(&agent.name),
                words::full_model(&agent.spec)
            ),
            TEXT,
            Some(Message::ChatWith(agent.id)),
            false,
        ));
    }
    if !item.worktree.as_os_str().is_empty() {
        let folder = item.worktree.display().to_string();
        facts = facts.push(link_row(
            Icon::Folder,
            "Folder",
            folder.clone(),
            MUTED,
            Some(Message::Copy(folder)),
            false,
        ));
    }
    facts = facts.push(link_row(
        Icon::Clock,
        "Last change",
        match ago(item.updated) {
            t if t == "now" => "just now".to_owned(),
            t => t,
        },
        MUTED,
        None,
        false,
    ));

    // The task as the team lead gave it: the worker's first message.
    let entries = worker.map(|a| a.transcript.as_slice()).unwrap_or_default();
    let brief = entries
        .first()
        .filter(|entry| matches!(entry.who, Who::From(_)));
    let mut body = column![facts].spacing(sp::S24);
    if let Some(percent) = card_design::percent(&item.design) {
        let color = item.design.accent.map_or(accent, accent_color);
        body = body.push(progress_line(percent, bar, color));
    }
    if !item.design.note.is_empty() {
        body = body.push(
            column![
                section("NOTE"),
                text(item.design.note.clone()).size(text_size::LABEL)
            ]
            .spacing(sp::S8)
            .padding([0.0, sp::S10]),
        );
    }
    if let Some(entry) = brief {
        let cut = popup_excerpt(&entry.text, 700);
        body = body.push(
            column![section("THE TASK"), rich(&cut)]
                .spacing(sp::S8)
                .padding([0.0, sp::S10]),
        );
    }
    let later = &entries[usize::from(brief.is_some()).min(entries.len())..];
    let mut activity = column![section("LATEST ACTIVITY")]
        .spacing(sp::S8)
        .padding([0.0, sp::S10]);
    if later.is_empty() {
        activity = activity.push(text("Nothing yet.").size(text_size::CAPTION).color(MUTED));
    }
    for entry in later.iter().rev().take(4).rev() {
        activity = activity.push(entry_view(entry, 280));
    }
    // What was said on the pull request, newest at the bottom.
    if !talk.is_empty() {
        let mut thread = column![section("PULL REQUEST CONVERSATION")]
            .spacing(sp::S8)
            .padding([0.0, sp::S10]);
        for (who, what) in talk.iter().rev().take(8).rev() {
            let cut = popup_excerpt(what, 600);
            thread = thread.push(
                container(
                    column![
                        row![
                            icon(Icon::Chat, icon_size::XS, BLUE),
                            text(words::agent(who))
                                .size(text_size::CAPTION)
                                .font(bold())
                                .color(BLUE)
                        ]
                        .spacing(sp::S6)
                        .align_y(Center),
                        rich(&cut),
                    ]
                    .spacing(sp::S6),
                )
                .width(Fill)
                .padding(sp::S10)
                .style(wash(BLUE, alpha::WASH, radius::MD)),
            );
        }
        body = body.push(thread);
    }
    body = body.push(activity);
    if !item.marks.history.is_empty() {
        let mut past = column![section("HISTORY")]
            .spacing(sp::S6)
            .padding([0.0, sp::S10]);
        for entry in item.marks.history.iter().rev().take(6) {
            let line = format!("{} · {}", ago(entry.at), entry.text);
            past = past.push(text(line).size(text_size::CAPTION).color(MUTED).width(Fill));
        }
        body = body.push(past);
    }

    let Summary { sentence, next, .. } = top;
    // One filled button for the next step; the others stay quiet.
    let mut steps = Row::new().spacing(sp::S10).align_y(Center);
    if let Some(agent) = worker {
        let chat = Message::ChatWith(agent.id);
        match next {
            Next::Retry => {
                steps = steps.push(
                    button(labeled(Icon::Refresh, "Retry", INK))
                        .padding(sp::BUTTON)
                        .style(solid(VIOLET))
                        .on_press(Message::Retry(agent.id)),
                );
            }
            Next::Answer => {
                steps = steps.push(
                    button(labeled(Icon::Chat, "Answer in chat", INK))
                        .padding(sp::BUTTON)
                        .style(solid(VIOLET))
                        .on_press(chat.clone()),
                );
            }
            Next::Merge | Next::Chat => {}
        }
    }
    if next == Next::Merge {
        steps = steps.push(
            button(labeled(Icon::Merge, "Merge", INK))
                .padding(sp::BUTTON)
                .style(solid(GREEN))
                .on_press(Message::Merge(item.id)),
        );
    }
    if let Some(agent) = worker
        && next != Next::Answer
    {
        let main = next == Next::Chat;
        let chat = button(labeled(
            Icon::Chat,
            "Chat with this worker",
            if main { INK } else { MUTED },
        ))
        .padding(sp::BUTTON)
        .on_press(Message::ChatWith(agent.id));
        steps = steps.push(if main {
            chat.style(solid(VIOLET))
        } else {
            chat.style(ghost(true))
        });
    }
    // The orchestrator's thread about this card, made on the first message.
    // Archived threads have their own entry points in chat and search.
    if let Some(chief) = project.chief().filter(|_| item.can_talk_about()) {
        let line = threads::card_line(project, chief, item, thread_open);
        let tint = if line.needs_you { ORANGE } else { MUTED };
        let mut label = labeled(Icon::Chat, words::TALK_ABOUT_CARD, tint);
        if line.needs_you || line.unread > 0 {
            label = label.push(threads::marks(&line));
        }
        steps = steps.push(
            button(label)
                .id(format!("talk-card:{}", item.id))
                .padding(sp::BUTTON)
                .style(ghost(true))
                .on_press(Message::TalkAboutCard(item.id)),
        );
    }
    let summary = container(
        column![
            text(sentence)
                .size(text_size::BODY)
                .shaping(text::Shaping::Advanced)
                .width(Fill),
            steps.wrap()
        ]
        .spacing(sp::S12),
    )
    .width(Fill)
    .padding(sp::S16)
    .style(wash(accent, alpha::TINT, radius::LG));

    // Destructive actions sit apart at the bottom, in red, and ask once.
    let removing = remove_ask == Some(item.id);
    let mut actions = Row::new().spacing(sp::S10).align_y(Center);
    actions = actions.push(if removing {
        let ask = if item.issue.is_some() {
            words::REMOVE_ASK_ISSUE
        } else {
            words::REMOVE_ASK
        };
        El::from(text(ask).size(text_size::CAPTION).color(TEXT).width(Fill))
    } else {
        space::horizontal().into()
    });
    if item.is_over() && !removing {
        let away = !item.is_archived();
        let word = if away { "Archive card" } else { "Unarchive" };
        actions = actions.push(
            button(labeled(Icon::Folder, word, MUTED))
                .padding(sp::BUTTON)
                .style(ghost(true))
                .on_press(Message::ArchiveCard(item.id, away)),
        );
    }
    if !item.is_over() && !removing {
        // Stops the worker and tells the team lead. Asks once before.
        let sure = cancel_ask == Some(item.id);
        actions = actions.push(
            button(labeled(
                Icon::Stop,
                if sure {
                    "Click again to cancel"
                } else {
                    "Cancel task"
                },
                RED,
            ))
            .padding(sp::BUTTON)
            .style(soft(RED))
            .on_press(Message::CancelCard(item.id)),
        );
    }
    if removing {
        // Keep sits under the original pointer. A double-click on Remove
        // card must not also confirm the removal.
        actions = actions
            .push(
                button(labeled(Icon::Trash, "Remove", INK))
                    .padding(sp::BUTTON)
                    .style(solid(RED))
                    .on_press(Message::DismissCard(item.id)),
            )
            .push(
                button(labeled(Icon::Close, "Keep", MUTED))
                    .padding([sp::S8, sp::S32])
                    .style(ghost(false))
                    .on_press(Message::AskRemove(None)),
            );
    } else {
        actions = actions.push(
            button(labeled(Icon::Trash, "Remove card", RED))
                .padding(sp::BUTTON)
                .style(soft(RED))
                .on_press(Message::AskRemove(Some(item.id))),
        );
    }

    let sheet = container(
        column![
            head,
            summary,
            scrollable(body).height(Fill),
            hline(),
            actions
        ]
        .spacing(sp::BLOCK),
    )
    .width(CARD_POPUP_W)
    .max_height(POPUP_MAX_H)
    .padding(sp::SHEET)
    .style(sheet(accent));

    // The sheet starts a little lower and rises into place while the
    // background darkens.
    let rise = Padding {
        top: (1.0 - progress) * 56.0,
        ..Padding::ZERO
    };
    let shade = shade(progress);
    opaque(
        mouse_area(
            center(container(opaque(sheet)).padding(rise).center_y(Fill))
                .style(panel(shade, shade, 0.0)),
        )
        .on_press(Message::ClosePopup),
    )
}

// ------------------------------------------------------------------ chat

/// Three dots that light up one after the other.
pub(crate) fn typing<'a>(app: &App, color: Color) -> El<'a> {
    let live = app.live();
    let dots = Row::with_children((0..3).map(|step| {
        // Read at draw time; the ticker below asks for the frames.
        container(Space::new().width(sp::S6).height(sp::S6))
            .style(move |theme| {
                let wave = if live {
                    ((crate::ambient::clock() * 5.0 - step as f32 * 0.9).sin() * 0.5 + 0.5).powi(2)
                } else {
                    1.0
                };
                let tint = color.scale_alpha(0.25 + 0.75 * wave);
                panel(tint, tint, radius::ROUND)(theme)
            })
            .into()
    }))
    .spacing(sp::S4)
    .align_y(Center);
    crate::ambient::animate(dots, live)
}

/// One line of text where `**bold**` and `` `code` `` are shown as such.
fn inline<'a>(source: &str, size: f32, color: Color) -> El<'a> {
    let mut spans: Vec<Span<'a, (), iced::Font>> = Vec::new();
    for (index, part) in source.split("**").enumerate() {
        for (inner, piece) in part.split('`').enumerate() {
            if piece.is_empty() {
                continue;
            }
            let mut item = span(piece.to_owned()).color(color);
            if inner % 2 == 1 {
                item = item
                    .font(iced::Font::MONOSPACE)
                    .color(mix(VIOLET, TEXT, 0.45));
            } else if index % 2 == 1 {
                item = item.font(bold()).color(TEXT);
            }
            spans.push(item);
        }
    }
    rich_text(spans).size(size).into()
}

/// An agent's message: headings, lists, bold and code look the part.
fn rich<'a>(source: &str) -> El<'a> {
    let code_box = |lines: Vec<String>| -> El<'a> {
        container(
            text(lines.join("\n"))
                .size(text_size::CAPTION)
                .font(iced::Font::MONOSPACE)
                .color(mix(VIOLET, TEXT, 0.6)),
        )
        .width(Fill)
        .padding(sp::S10)
        .style(panel(BG, LINE, radius::MD))
        .into()
    };
    let mut block = Column::new().spacing(sp::S6);
    let mut code: Option<Vec<String>> = None;
    let source: Vec<&str> = source.lines().collect();
    let mut next = 0;
    while let Some(&line) = source.get(next) {
        next += 1;
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            match code.take() {
                Some(lines) => block = block.push(code_box(lines)),
                None => code = Some(Vec::new()),
            }
            continue;
        }
        if let Some(lines) = &mut code {
            lines.push(line.to_owned());
            continue;
        }
        if let Some((table, taken)) = table::parse(&source[next - 1..]) {
            next += taken - 1;
            block = block.push(rich_table(table));
        } else if trimmed.is_empty() {
            block = block.push(Space::new().height(sp::S2));
        } else if trimmed.starts_with('#') {
            let title = trimmed.trim_start_matches('#').trim().replace("**", "");
            block = block.push(text(title).size(text_size::BODY).font(bold()));
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            block = block.push(
                row![
                    text("•").size(text_size::LABEL).color(VIOLET),
                    inline(rest, text_size::LABEL, TEXT)
                ]
                .spacing(sp::S8),
            );
        } else {
            block = block.push(inline(trimmed, text_size::LABEL, TEXT));
        }
    }
    if let Some(lines) = code {
        block = block.push(code_box(lines));
    }
    block.into()
}

/// The room around the words of a table cell.
const CELL: (f32, f32) = (sp::S8, sp::S4);

/// A table as a grid with thin lines. `natural` is how wide each column would
/// like to be; `cell` shows the words at a row and column, in that width. A
/// table too wide for the chat scrolls sideways.
fn grid<'a>(
    align: Vec<Align>,
    natural: Vec<f32>,
    rows: usize,
    cell: impl Fn(usize, usize, f32) -> El<'a> + 'a,
) -> El<'a> {
    iced::widget::responsive(move |size| {
        let count = natural.len();
        // The cells' padding, the lines between them and the frame.
        let around = count as f32 * (2.0 * CELL.0 + 1.0) + 1.0;
        let widths = table::fit(&natural, size.width - around);
        let total = widths.iter().sum::<f32>() + around;
        let columns = widths.iter().enumerate().map(|(column, &width)| {
            let cell = &cell;
            let side = match align[column] {
                Align::Left => iced::alignment::Horizontal::Left,
                Align::Center => iced::alignment::Horizontal::Center,
                Align::Right => iced::alignment::Horizontal::Right,
            };
            // A box as wide as the column, so that the words can sit on
            // either side of it.
            let boxed = move |row: usize| -> El<'a> {
                container(cell(row, column, width))
                    .width(width)
                    .align_x(side)
                    .into()
            };
            iced::widget::table::column(boxed(0), boxed).width(width)
        });
        let lines = iced::widget::table(columns, 1..rows)
            .padding_x(CELL.0)
            .padding_y(CELL.1);
        // The table lets its first column fill what is left, so it is told
        // its exact width.
        let framed = container(container(lines).width(total - 2.0))
            .padding(sp::HAIR)
            .style(panel(BG, LINE, radius::SM));
        scrollable(framed)
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new()
                    .width(sp::S4)
                    .scroller_width(sp::S4)
                    .spacing(sp::S4),
            ))
            .into()
    })
    .height(Length::Shrink)
    .into()
}

/// How wide each column of a table would like to be.
fn natural_widths<'w>(
    columns: usize,
    cells: impl Iterator<Item = (&'w str, iced::Font)>,
) -> Vec<f32> {
    /// Longer words wrap even when there is room.
    const WIDEST: f32 = 280.0;
    let mut widths = vec![16.0_f32; columns];
    for (at, (words, font)) in cells.enumerate() {
        let column = &mut widths[at % columns];
        *column = column.max(words_width(words, text_size::LABEL, font, WIDEST));
    }
    widths
}

/// A table that is only looked at, such as in a reply still being written.
fn rich_table<'a>(table: table::Table) -> El<'a> {
    let rows: Vec<Vec<String>> = std::iter::once(table.header).chain(table.rows).collect();
    let natural = natural_widths(
        table.align.len(),
        rows.iter().enumerate().flat_map(|(row, cells)| {
            let font = if row == 0 {
                bold()
            } else {
                iced::Font::DEFAULT
            };
            cells.iter().map(move |words| (words.as_str(), font))
        }),
    );
    let count = rows.len();
    grid(table.align, natural, count, move |row, column, width| {
        let words = &rows[row][column];
        let words = if row == 0 && !words.is_empty() {
            format!("**{}**", words.replace("**", ""))
        } else {
            words.clone()
        };
        container(inline(&words, text_size::LABEL, TEXT))
            .max_width(width)
            .into()
    })
}

/// The icon for one step an agent took.
fn step_icon(line: &str) -> Icon {
    match line.split(' ').next().unwrap_or_default() {
        "Editing" | "Writing" => Icon::Code,
        "Reading" => Icon::Eye,
        "Searching" => Icon::Search,
        "Running" => Icon::Cpu,
        _ => Icon::Settings,
    }
}

/// The steps an agent took in a row, as one compact list.
fn steps<'a>(
    app: &App,
    entries: &'a [Entry],
    rows: &'a [LiveRow],
    running: bool,
    open: bool,
    toggle: Message,
) -> El<'a> {
    const SHOWN: usize = 8;
    let count = entries.len();
    let last_text = entries.last().map(|e| e.text.as_str()).unwrap_or_default();
    let title = match entries {
        [one] if running => one.text.clone(),
        [one] => chatlog::plain(&one.text, false),
        _ => chatlog::summary(entries.iter().map(|e| e.text.as_str())),
    };
    // One line that says how much happened; a click unfolds the steps.
    // Steps with live rows stay open, so results are seen as they arrive.
    let unfolded = open || running || !rows.is_empty();
    let lead: El<'a> = if running {
        spinner(app, BLUE)
    } else {
        icon(Icon::CheckCircle, icon_size::SM, GREEN)
    };
    let head = button(
        row![
            lead,
            text(title)
                .size(text_size::CAPTION)
                .font(bold())
                .color(if running { TEXT } else { MUTED }),
            container(
                text(if unfolded || !running { "" } else { last_text })
                    .size(text_size::CAPTION)
                    .font(iced::Font::MONOSPACE)
                    .color(MUTED)
                    .wrapping(text::Wrapping::None)
            )
            .width(Fill)
            .clip(true),
            icon(
                if unfolded {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                icon_size::SM,
                MUTED
            ),
        ]
        .spacing(sp::S8)
        .align_y(Center),
    )
    .width(Fill)
    .padding([sp::S8, sp::S10])
    .style(ghost(false))
    .on_press(toggle);
    let mut all = column![head];
    if unfolded {
        let hidden = count.saturating_sub(SHOWN);
        let mut list = Column::new().spacing(sp::S8);
        if hidden > 0 {
            list = list.push(
                text(format!("{hidden} earlier steps"))
                    .size(text_size::CAPTION)
                    .color(MUTED),
            );
        }
        let last = count - hidden - 1;
        for (index, entry) in entries[hidden..].iter().enumerate() {
            // The last rows belong to the last steps.
            let live = rows
                .len()
                .checked_sub(count - hidden - index)
                .map(|at| &rows[at]);
            let state = live.map(|r| r.state);
            let active = match state {
                Some(state) => state == RowState::Running,
                None => running && index == last,
            };
            let lead: El<'a> = if active {
                spinner(app, BLUE)
            } else {
                match state {
                    Some(RowState::Failed) => icon(Icon::Close, icon_size::SM, ORANGE),
                    Some(RowState::Done) => icon(Icon::CheckCircle, icon_size::SM, GREEN),
                    _ => icon(step_icon(&entry.text), icon_size::SM, MUTED),
                }
                .into()
            };
            let words = if active {
                entry.text.clone()
            } else {
                chatlog::plain(&entry.text, state == Some(RowState::Failed))
            };
            list = list.push(
                row![
                    lead,
                    text(words)
                        .size(text_size::CAPTION)
                        .font(iced::Font::MONOSPACE)
                        .color(if active { TEXT } else { MUTED })
                ]
                .spacing(sp::S10)
                .align_y(Center),
            );
            // What the tool gave back, as one short line under the step.
            if let Some(preview) = live.and_then(LiveRow::result)
                && !preview.is_empty()
            {
                let tint = if state == Some(RowState::Failed) {
                    ORANGE
                } else {
                    MUTED
                };
                list = list.push(
                    container(
                        text(preview)
                            .size(text_size::CAPTION)
                            .font(iced::Font::MONOSPACE)
                            .color(tint)
                            .wrapping(text::Wrapping::None)
                            .shaping(text::Shaping::Advanced),
                    )
                    .width(Fill)
                    .padding(Padding::ZERO.left(sp::S24))
                    .clip(true),
                );
            }
        }
        all = all.push(hline()).push(container(list).padding(sp::BUTTON));
    }
    container(all)
        .width(Fill)
        .padding(sp::HAIR)
        .clip(true)
        .style(panel(BG, LINE, radius::MD))
        .into()
}

/// A small name line above a message.
fn byline<'a>(which: Icon, name: String, color: Color) -> El<'a> {
    row![
        icon(which, icon_size::SM, color),
        text(name)
            .size(text_size::CAPTION)
            .font(bold())
            .color(color)
    ]
    .spacing(sp::S6)
    .align_y(Center)
    .into()
}

/// The look of one run of selectable text.
#[derive(Clone, Copy)]
struct Ink {
    size: f32,
    color: Color,
    font: iced::Font,
    line_height: f32,
}

fn mark_format(mark: &Mark, _: &iced::Theme) -> highlighter::Format<iced::Font> {
    let (color, font) = match mark {
        Mark::Bold => (TEXT, Some(bold())),
        Mark::Code => (mix(VIOLET, TEXT, 0.45), Some(iced::Font::MONOSPACE)),
        Mark::Bullet => (VIOLET, None),
    };
    highlighter::Format {
        color: Some(color),
        font,
    }
}

/// Text that can be selected with the mouse and copied with Ctrl+C: a text
/// editor with no frame, as tall as its words, that takes no edits.
fn selectable<'a>(
    key: u64,
    at: usize,
    part: &'a select::Part,
    ink: Ink,
) -> iced::widget::TextEditor<'a, Painter, Message> {
    let marks = match &part.block {
        Block::Text(_, marks) => marks.clone(),
        _ => Default::default(),
    };
    selectable_words(key, at, &part.content, marks, ink)
}

fn selectable_words<'a>(
    key: u64,
    at: usize,
    content: &'a iced::widget::text_editor::Content,
    marks: select::Marks,
    ink: Ink,
) -> iced::widget::TextEditor<'a, Painter, Message> {
    iced::widget::text_editor(content)
        .on_action(move |action| Message::Select(key, at, action))
        .highlight_with::<Painter>((key, at, marks), mark_format)
        .size(ink.size)
        .font(ink.font)
        .line_height(ink.line_height)
        .padding(0)
        .style(move |theme, status| {
            let mut look = iced::widget::text_editor::default(theme, status);
            look.background = iced::Background::Color(Color::TRANSPARENT);
            look.border = iced::Border::default();
            look.value = ink.color;
            look.selection = crate::style::CHAT_SELECTION;
            look
        })
}

/// How wide plain words are when wrapped at `most`.
pub(crate) fn words_width(words: &str, size: f32, font: iced::Font, most: f32) -> f32 {
    use iced::advanced::text::{Paragraph, Renderer, Text};
    let paragraph = <iced::Renderer as Renderer>::Paragraph::with_text(Text {
        content: words,
        bounds: iced::Size::new(most, f32::INFINITY),
        size: size.into(),
        line_height: text::LineHeight::default(),
        font,
        align_x: text::Alignment::Default,
        align_y: iced::alignment::Vertical::Top,
        shaping: text::Shaping::Advanced,
        wrapping: text::Wrapping::Word,
    });
    // A pixel to spare, so that rounding never wraps a word more.
    paragraph.min_width().ceil() + 1.0
}

/// A small button that copies `words`.
fn copy_button<'a>(words: &str) -> El<'a> {
    copy_action(Message::Copy(words.to_owned()))
}

fn copy_action<'a>(message: Message) -> El<'a> {
    button(icon(Icon::Copy, icon_size::XS, MUTED))
        .padding(sp::CHIP)
        .style(ghost(false))
        .on_press(message)
        .into()
}

/// A table whose cells can each be selected and copied.
fn selectable_table<'a>(
    key: u64,
    at: usize,
    part: &'a select::Part,
    align: &'a [Align],
    rows: &'a [Vec<select::Cell>],
    ink: Ink,
) -> El<'a> {
    // Bold and code are wider than plain words, so they are measured as such.
    let font = |row: usize, (_, marks): &select::Cell| {
        let has = |wanted: Mark| marks.iter().flatten().any(|(_, mark)| *mark == wanted);
        if has(Mark::Code) {
            iced::Font::MONOSPACE
        } else if row == 0 || has(Mark::Bold) {
            bold()
        } else {
            iced::Font::DEFAULT
        }
    };
    let natural = natural_widths(
        align.len(),
        rows.iter().enumerate().flat_map(|(row, cells)| {
            cells
                .iter()
                .map(move |cell| (cell.0.as_str(), font(row, cell)))
        }),
    );
    grid(
        align.to_vec(),
        natural,
        rows.len(),
        move |row, column, width| {
            let index = row * align.len() + column;
            let cell = &rows[row][column];
            // A right or centred cell is only as wide as its words, so that
            // the table can place it.
            let width = match align[column] {
                Align::Left => width,
                _ => words_width(&cell.0, ink.size, font(row, cell), width).min(width),
            };
            let ink = if row == 0 {
                Ink {
                    color: TEXT,
                    font: bold(),
                    ..ink
                }
            } else {
                ink
            };
            selectable_words(
                key,
                select::cell_id(at, index),
                &part.cells[index],
                cell.1.clone(),
                ink,
            )
            .width(width)
            .into()
        },
    )
}

/// A message's blocks, selectable, with a Copy button on each code block.
fn chat_text<'a>(
    texts: &'a Texts,
    kind: Kind,
    source: &str,
    size: f32,
    color: Color,
) -> Option<El<'a>> {
    let key = select::key(kind, source);
    let parts = texts.get(key)?;
    let words = Ink {
        size,
        color,
        font: iced::Font::DEFAULT,
        line_height: 1.45,
    };
    let blocks = parts
        .iter()
        .enumerate()
        .map(|(at, part)| match &part.block {
            Block::Heading(_) => selectable(
                key,
                at,
                part,
                Ink {
                    size: text_size::BODY,
                    color: TEXT,
                    font: bold(),
                    ..words
                },
            )
            .into(),
            Block::Text(..) => selectable(key, at, part, words).into(),
            Block::Table(align, rows) => selectable_table(key, at, part, align, rows, words),
            Block::Code(code) => {
                let ink = Ink {
                    size: text_size::CAPTION,
                    color: mix(VIOLET, TEXT, 0.6),
                    font: iced::Font::MONOSPACE,
                    line_height: 1.3,
                };
                let area = container(selectable(key, at, part, ink))
                    .width(Fill)
                    .padding(Padding::new(sp::S10).right(sp::S36))
                    .style(panel(BG, LINE, radius::MD));
                let copy = container(copy_button(code))
                    .align_right(Fill)
                    .padding(sp::S6);
                iced::widget::stack![area, copy].into()
            }
        });
    Some(Column::with_children(blocks).spacing(sp::S6).into())
}

/// A message's words. A long one shows its first part until opened.
fn long<'a>(texts: &'a Texts, words: &'a str, open: bool, toggle: Message) -> El<'a> {
    let shown = |source: &'a str| {
        chat_text(texts, Kind::Markdown, source, text_size::LABEL, TEXT)
            .unwrap_or_else(|| rich(source))
    };
    let Some(first) = chatlog::cut(words) else {
        return shown(words);
    };
    let link = button(
        text(if open { "Show less" } else { "Show more" })
            .size(text_size::CAPTION)
            .color(BLUE),
    )
    .padding(sp::CHIP)
    .style(ghost(false))
    .on_press(toggle);
    column![shown(if open { words } else { first }), link]
        .spacing(sp::S6)
        .into()
}

/// What a reply asked the app to do.
pub(crate) fn action_chips<'a>(chips: &[String]) -> El<'a> {
    Row::with_children(chips.iter().map(|chip| pill(words::chip(chip), BLUE)))
        .spacing(sp::S6)
        .wrap()
        .into()
}

/// The hidden part of a finished turn, as one row that opens it.
fn turn_fold<'a>(hidden: &[&'a Entry], open: bool, toggle: Message) -> El<'a> {
    let count = hidden.len();
    let tools = hidden.iter().filter(|e| e.who == Who::Tool);
    let done = chatlog::summary(tools.map(|e| e.text.as_str()));
    let noun = if count == 1 { "step" } else { "steps" };
    let mut label = format!("{count} {noun}");
    if !done.is_empty() {
        label = format!("{label}  ·  {done}");
    }
    let arrow = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    button(
        row![
            icon(Icon::CheckCircle, icon_size::SM, GREEN),
            container(
                text(label)
                    .size(text_size::CAPTION)
                    .color(MUTED)
                    .wrapping(text::Wrapping::None)
            )
            .width(Fill)
            .clip(true),
            icon(arrow, icon_size::SM, MUTED),
        ]
        .spacing(sp::S8)
        .align_y(Center),
    )
    .width(Fill)
    .padding([sp::S8, sp::S10])
    .style(ghost(true))
    .on_press(toggle)
    .into()
}

/// A question in the chat: its buttons while open, then the receipt.
fn question_card<'a>(
    // The question and its actions, as the chat view shows them.
    words: El<'a>,
    actions: El<'a>,
    agent: AgentId,
    entry: &'a Entry,
    asked: &'a Question,
    speaker: &str,
) -> El<'a> {
    let (tint, label) = match &asked.answer {
        Answer::Pending => (ORANGE, "asks you"),
        Answer::Answered(_) => (GREEN, "asked"),
        Answer::Cancelled => (MUTED, "asked"),
    };
    let body = question::text(entry);
    let note = |which: Icon, ink: Color, words: String| -> El<'a> {
        row![
            icon(which, icon_size::SM, ink),
            text(words)
                .size(text_size::CAPTION)
                .color(ink)
                .shaping(text::Shaping::Advanced)
        ]
        .spacing(sp::S8)
        .align_y(Center)
        .into()
    };
    let foot: El<'a> = match &asked.answer {
        Answer::Pending => {
            let choices = question::choices(body, &asked.options);
            if choices.is_empty() {
                text("Reply in the box below.")
                    .size(text_size::CAPTION)
                    .color(MUTED)
                    .into()
            } else {
                Row::with_children(choices.into_iter().enumerate().map(|(at, choice)| {
                    let deny = choice.label == "Deny";
                    let press = button(
                        text(choice.label)
                            .size(text_size::CAPTION)
                            .font(bold())
                            .shaping(text::Shaping::Advanced),
                    )
                    .padding([sp::S6, sp::S12])
                    .on_press(Message::Choose(agent, asked.id, at));
                    if deny {
                        press.style(ghost(true)).into()
                    } else {
                        press.style(solid(VIOLET)).into()
                    }
                }))
                .spacing(sp::S8)
                .wrap()
                .into()
            }
        }
        Answer::Answered(chosen) => {
            note(Icon::CheckCircle, GREEN, format!("You answered: {chosen}"))
        }
        Answer::Cancelled => note(Icon::Close, MUTED, "Cancelled before an answer".to_owned()),
    };
    container(
        column![
            row![
                byline(Icon::Alert, format!("{speaker} {label}"), tint),
                space::horizontal(),
                actions,
            ]
            .align_y(Center),
            words,
            foot
        ]
        .spacing(sp::S8),
    )
    .width(Fill)
    .padding(sp::S12)
    .style(note_box(tint))
    .into()
}

/// The Undo button on the line of a repo the orchestrator added.
fn undo_button<'a>(entry: &Entry) -> Option<El<'a>> {
    let Some(RepoLine::Added(added)) = &entry.repo_line else {
        return None;
    };
    (!added.undone).then(|| {
        button(text("Undo").size(text_size::CAPTION).font(bold()))
            .padding(sp::CHIP)
            .style(ghost(true))
            .on_press(Message::UndoRepo(added.lead))
            .into()
    })
}

/// One message in the chat.
fn message_view<'a>(
    texts: &'a Texts,
    entry: &'a Entry,
    speaker: &str,
    open: bool,
    toggle: Message,
) -> El<'a> {
    match &entry.who {
        Who::User => {
            let key = select::key(Kind::Plain, &entry.text);
            let bubble: El<'a> = match texts.get(key).and_then(<[_]>::first) {
                // An editor alone is as wide as it may be, so it is told
                // the width of its words.
                Some(part) => selectable(
                    key,
                    0,
                    part,
                    Ink {
                        size: text_size::LABEL,
                        color: TEXT,
                        font: iced::Font::DEFAULT,
                        line_height: 1.3,
                    },
                )
                .width(words_width(
                    &entry.text,
                    text_size::LABEL,
                    iced::Font::DEFAULT,
                    394.0,
                ))
                .into(),
                None => text(&entry.text)
                    .size(text_size::LABEL)
                    .shaping(text::Shaping::Advanced)
                    .into(),
            };
            row![
                space::horizontal(),
                copy_button(&entry.text),
                container(bubble)
                    .max_width(420)
                    .padding([sp::S10, sp::S14])
                    .style(panel(
                        mix(CARD, VIOLET, 0.30),
                        VIOLET.scale_alpha(alpha::STRONG),
                        radius::LG
                    )),
            ]
            .spacing(sp::S4)
            .into()
        }
        Who::Agent => {
            let mut head = row![
                byline(Icon::Cpu, speaker.to_owned(), GREEN),
                space::horizontal(),
            ]
            .align_y(Center);
            let mut all = Column::new().spacing(sp::S4);
            // A reply can be nothing but its actions.
            if !entry.text.is_empty() {
                // Copy the answer.
                head = head.push(copy_button(&entry.text));
            }
            all = all.push(head);
            if !entry.text.is_empty() {
                all = all.push(long(texts, &entry.text, open, toggle));
            }
            if !entry.chips.is_empty() {
                all = all.push(action_chips(&entry.chips));
            }
            all.into()
        }
        Who::From(from) => container(
            column![
                row![
                    byline(Icon::Chat, format!("{} reports", words::agent(from)), BLUE),
                    space::horizontal(),
                    copy_button(&entry.text),
                ]
                .align_y(Center),
                long(texts, &entry.text, open, toggle)
            ]
            .spacing(sp::S6),
        )
        .width(Fill)
        .padding(sp::S12)
        .style(note_box(BLUE))
        .into(),
        Who::System => container(
            row![
                icon(Icon::Alert, icon_size::SM, ORANGE),
                container(
                    chat_text(texts, Kind::Note, &entry.text, text_size::CAPTION, MUTED)
                        .unwrap_or_else(|| inline(&entry.text, SMALL, MUTED))
                )
                .width(Fill),
                copy_button(&entry.text),
            ]
            .push(undo_button(entry))
            .spacing(sp::S8),
        )
        .width(Fill)
        .padding(sp::BUTTON)
        .style(panel(
            mix(LANE, ORANGE, 0.05),
            ORANGE.scale_alpha(alpha::FILL),
            radius::MD,
        ))
        .into(),
        Who::Tool => fact(step_icon(&entry.text), entry.text.clone(), MUTED),
    }
}

pub mod chat;
mod columns;
mod digest_card;
mod empty;
mod fit;
mod plan;
pub mod strip;
pub mod threads;
mod update_card;

/// How many of the newest entries the chat shows.
pub const CHAT_SHOWN: usize = 120;

/// The messages of the chat: the new view, or the old one when the user asked
/// for it in the settings.
fn chat_log<'a>(
    app: &'a App,
    project: &'a Project,
    agent: &'a Agent,
    speaker: &str,
    above: Option<El<'a>>,
    below: Vec<El<'a>>,
) -> El<'a> {
    if !app.state.old_chat {
        return chat::log(app, project, agent, speaker, above, below);
    }
    let skip = agent.transcript.len().saturating_sub(CHAT_SHOWN);
    let entries = &agent.transcript[skip..];
    let live = chat::live_text(agent);
    let mut log = Column::new().spacing(sp::S14).padding(PAD).extend(above);
    // The tool calls of the running turn are the last steps of the chat.
    let rows: &[LiveRow] = if agent.busy { &agent.rows } else { &[] };
    let mut steps_left = entries.iter().filter(|e| e.who == Who::Tool).count();
    let mut index = 0;
    // The finished turns show their answer; the rest is behind one row each.
    let folds = chatlog::folds(entries, agent.busy.then_some(agent.turn_started));
    let opened = |key: usize| app.steps_open.contains(&(agent.id, key));
    while index < entries.len() {
        if let Some(first) = folds[index] {
            let key = (skip + first) | chatlog::TURN;
            if first == index {
                let hidden: Vec<&Entry> = entries
                    .iter()
                    .zip(&folds)
                    .filter(|(_, fold)| **fold == Some(first))
                    .map(|(entry, _)| entry)
                    .collect();
                let toggle = Message::ToggleSteps(agent.id, key);
                log = log.push(turn_fold(&hidden, opened(key), toggle));
            }
            if !opened(key) {
                steps_left -= usize::from(entries[index].who == Who::Tool);
                index += 1;
                continue;
            }
        }
        if entries[index].who == Who::Tool {
            let from = index;
            while index < entries.len()
                && entries[index].who == Who::Tool
                && folds[index] == folds[from]
            {
                index += 1;
            }
            let running = agent.busy && index == entries.len() && live.is_empty();
            let key = (agent.id, skip + from);
            steps_left -= index - from;
            log = log.push(steps(
                app,
                &entries[from..index],
                &rows[..rows.len().saturating_sub(steps_left)],
                running,
                app.steps_open.contains(&key),
                Message::ToggleSteps(key.0, key.1),
            ));
        } else {
            let entry = &entries[index];
            let key = (skip + index) | chatlog::MORE;
            log = log.push(match (&entry.question, &entry.report) {
                (Some(asked), _) => {
                    let body = question::text(entry);
                    let words = chat_text(&app.texts, Kind::Markdown, body, text_size::LABEL, TEXT)
                        .unwrap_or_else(|| rich(body));
                    question_card(words, copy_button(body), agent.id, entry, asked, speaker)
                }
                (None, Some(report)) => update_card::view(
                    entry,
                    report,
                    speaker,
                    opened(key),
                    Message::ToggleSteps(agent.id, key),
                    true,
                ),
                (None, None) => message_view(
                    &app.texts,
                    entry,
                    speaker,
                    opened(key),
                    Message::ToggleSteps(agent.id, key),
                ),
            });
            index += 1;
        }
    }
    scrollable(log.extend(below))
        .height(Fill)
        .width(Fill)
        .anchor_bottom()
        .into()
}

fn chat<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let chief_id = project.chief().map(|a| a.id);
    let Some(agent) = app.selected.and_then(|id| project.agent(id)) else {
        return container(
            text("Click the orchestrator, a team lead or a card to chat with it.")
                .size(text_size::LABEL)
                .color(MUTED),
        )
        .width(app.pane_width(Side::Right))
        .height(Fill)
        .padding(PAD)
        .style(panel(PANEL, PANEL, 0.0))
        .into();
    };
    let is_chief = agent.role == Role::Chief;
    let (title, speaker) = match &agent.role {
        Role::Chief => ("Orchestrator".to_owned(), "Orchestrator".to_owned()),
        Role::Lead { repo } => {
            let name = project
                .repos
                .get(*repo)
                .map(|r| r.name.as_str())
                .unwrap_or_default();
            (format!("Team lead · {name}"), format!("Lead of {name}"))
        }
        Role::Worker { card, .. } => (
            project
                .cards
                .iter()
                .find(|c| c.id == *card)
                .map(|c| c.title.clone())
                .unwrap_or_else(|| "Worker".to_owned()),
            "Worker".to_owned(),
        ),
    };
    let tool = tool_color(Some(agent));
    let mut head = Row::new().spacing(sp::S10).align_y(Center);
    if !is_chief && let Some(chief) = chief_id {
        head = head.push(icon_button(Icon::Back, Message::SelectAgent(chief)));
    }
    head = head.push(
        container(icon(Icon::Cpu, icon_size::MD, tool))
            .center_x(34)
            .center_y(34)
            .style(panel(
                tool.scale_alpha(alpha::TINT),
                tool.scale_alpha(alpha::EDGE),
                radius::MD,
            )),
    );
    let status = status::of_agent(project, agent);
    let tint = status_color(&status);
    let mark: El<'a> = if agent.busy {
        typing(app, tint)
    } else if status.needs_you() {
        icon(Icon::User, icon_size::SM, tint).into()
    } else {
        dot(tint)
    };
    let state: El<'a> = row![
        mark,
        text(status.text(offset()))
            .size(text_size::CAPTION)
            .color(tint)
    ]
    .spacing(sp::S8)
    .align_y(Center)
    .into();
    head = head.push(
        column![
            text(title).size(text_size::TITLE).font(bold()),
            row![
                model_chip(&agent.spec, text_size::CAPTION),
                text("·").size(text_size::CAPTION).color(MUTED),
                state
            ]
            .spacing(sp::S8)
            .align_y(Center),
        ]
        .spacing(sp::S4)
        .width(Fill),
    );

    // The lines around the messages: the same in both views.
    let help = agent.transcript.is_empty().then(|| empty::chat(is_chief));
    let (above, below) = chat::extras(app, agent, &status, &speaker, help);
    let log = chat_log(app, project, agent, &speaker, above, below);

    // Jump between the orchestrator and the team leads without leaving
    // the chat.
    let mut tabs = Row::new().spacing(sp::S6);
    for other in &project.agents {
        let name = match &other.role {
            Role::Chief => "Orchestrator".to_owned(),
            Role::Lead { repo } => project
                .repos
                .get(*repo)
                .map(|r| r.name.clone())
                .unwrap_or_default(),
            Role::Worker { .. } if other.id == agent.id => "This worker".to_owned(),
            Role::Worker { .. } => continue,
        };
        let state = status_color(&status::of_agent(project, other));
        tabs = tabs.push(
            button(
                row![dot(state), text(name).size(text_size::CAPTION)]
                    .spacing(sp::S8)
                    .align_y(Center),
            )
            .padding(sp::BUTTON_SM)
            .style(nav(other.id == agent.id))
            .on_press(Message::SelectAgent(other.id)),
        );
    }

    let threads: El<'a> = match project.chief() {
        Some(chief) if is_chief && !app.state.old_chat => {
            column![threads::view(app, project, chief), hline()].into()
        }
        _ => Space::new().into(),
    };
    let content = column![
        bar(head),
        hline(),
        container(tabs.wrap()).padding([sp::S4, sp::S14]),
        hline(),
        threads,
        digest_card::view(app, project, is_chief),
        strip::view(app, project, agent),
        hline(),
        log,
        hline(),
        container(chat::composer(app, agent)).padding(sp::S14),
    ];
    container(content)
        .width(app.pane_width(Side::Right))
        .height(Fill)
        .style(panel(PANEL, PANEL, 0.0))
        .into()
}

/// One message in a small space, such as the card popup. Long ones are cut
/// to `limit` characters.
fn entry_view(entry: &Entry, limit: usize) -> El<'_> {
    let (name, color, fill) = match &entry.who {
        Who::User => ("You".to_owned(), VIOLET, mix(CARD, VIOLET, 0.16)),
        Who::Agent => ("Agent".to_owned(), GREEN, CARD),
        Who::From(from) => (format!("From {}", words::agent(from)), BLUE, LANE),
        Who::System => ("App".to_owned(), ORANGE, LANE),
        Who::Tool => return fact(step_icon(&entry.text), entry.text.clone(), MUTED),
    };
    let shown: String = if entry.text.is_empty() {
        let chips: Vec<String> = entry.chips.iter().map(|c| words::chip(c)).collect();
        chips.join(" · ")
    } else {
        popup_excerpt(&entry.text, limit)
    };
    let body = column![
        text(name)
            .size(text_size::CAPTION)
            .font(bold())
            .color(color),
        text(shown)
            .size(text_size::LABEL)
            .color(TEXT)
            .shaping(text::Shaping::Advanced),
    ]
    .spacing(sp::S4);
    container(body)
        .width(Fill)
        .padding(sp::S12)
        .style(panel(fill, LINE, radius::LG))
        .into()
}

// ------------------------------------------------------ forms + settings

/// A titled block: the words on top, the control under them.
fn field<'a>(label: &'a str, help: &'a str, control: El<'a>) -> El<'a> {
    let mut words = column![text(label).size(text_size::BODY).font(semibold())].spacing(sp::S4);
    if !help.is_empty() {
        words = words.push(text(help).size(text_size::CAPTION).color(MUTED));
    }
    column![words, control].spacing(sp::S12).into()
}

/// Rows in one quiet group, with a soft line between them. Settings and
/// the agent popup put their rows in groups instead of a box per row.
fn rows<'a>(items: Vec<El<'a>>) -> El<'a> {
    container(lined(items, sp::S20))
        .width(Fill)
        .style(crate::style::group)
        .into()
}

/// Rows with a soft line between them and no box around them, for a place
/// that is already a box, such as a popup.
fn lined<'a>(items: Vec<El<'a>>, side: f32) -> El<'a> {
    let mut list = Column::new();
    for (at, item) in items.into_iter().enumerate() {
        if at > 0 {
            list = list.push(rule::horizontal(sp::HAIR).style(soft_line));
        }
        list = list.push(container(item).width(Fill).padding([sp::GROUP, side]));
    }
    list.into()
}

fn text_field<'a>(
    hint: &'a str,
    value: &'a str,
    on_input: impl Fn(String) -> Message + 'a,
) -> El<'a> {
    text_input(hint, value)
        .on_input(on_input)
        .padding(sp::FIELD)
        .size(text_size::BODY)
        .style(input)
        .into()
}

/// A number with minus and plus buttons.
fn stepper<'a>(value: String, step: fn(i32) -> Message) -> El<'a> {
    row![
        icon_button(Icon::Minus, step(-1)),
        container(text(value).size(text_size::BODY).font(bold())).center_x(64),
        icon_button(Icon::Plus, step(1)),
    ]
    .spacing(sp::S6)
    .align_y(Center)
    .into()
}

/// A settings row: words on the left, the control on the right.
fn setting<'a>(label: &'a str, help: &'a str, control: El<'a>) -> El<'a> {
    row![
        column![
            text(label).size(text_size::BODY).font(semibold()),
            text(help).size(text_size::CAPTION).color(MUTED)
        ]
        .spacing(sp::S4)
        .width(Fill),
        control,
    ]
    .spacing(sp::S24)
    .align_y(Center)
    .into()
}

pub(super) fn mode_picker<'a>(mode: Mode) -> El<'a> {
    segmented(
        [
            (
                "Ask me".to_owned(),
                mode == Mode::AskMe,
                Message::SetMode(Mode::AskMe),
            ),
            (
                "Autopilot".to_owned(),
                mode == Mode::Autopilot,
                Message::SetMode(Mode::Autopilot),
            ),
        ],
        false,
    )
}

/// "You are": the three profiles as one segmented control.
fn profile_picker<'a>(profile: Profile) -> El<'a> {
    let option = |label: &str, value: Profile| {
        (
            label.to_owned(),
            profile == value,
            Message::SetProfile(value),
        )
    };
    segmented(
        [
            option("A developer", Profile::Developer),
            option("Not a coder", Profile::NotCoder),
            option("Let the AI decide", Profile::Auto),
        ],
        false,
    )
}

/// A segmented control: a few options side by side, the chosen one filled
/// violet with white text and the others outlined. Every pick among a few
/// in the app is drawn by this, so "which one is chosen" always looks the
/// same (#461). Pressing the chosen one does nothing.
fn segmented<'a>(
    options: impl IntoIterator<Item = (String, bool, Message)>,
    small: bool,
) -> El<'a> {
    let (size, pad) = if small {
        (text_size::CAPTION, [sp::S4, sp::S10])
    } else {
        (text_size::LABEL, [sp::S8, sp::S16])
    };
    let mut line = Row::new().spacing(sp::S4).align_y(Center);
    for (label, on, message) in options {
        let press = if on {
            Message::AlreadyChosen
        } else {
            message.clone()
        };
        line = line.push(option_button(
            text(label).size(size).font(semibold()),
            on,
            pad,
            format!("segment:{message:?}"),
            press,
        ));
    }
    line.wrap().into()
}

/// One option drawn as chosen or not: the only button painted with
/// [`choice`], so "on" looks the same everywhere. `id` keeps the keyboard
/// ring on it when it changes.
fn option_button<'a>(
    content: impl Into<El<'a>>,
    on: bool,
    pad: [f32; 2],
    id: String,
    message: Message,
) -> crate::focus::Button<'a> {
    button(content)
        .padding(pad)
        .style(choice(on))
        .id(id)
        .on_press(message)
}

/// A filter that is on or off, such as "Needs you" on the Plan page. On, it
/// is filled like a chosen option and shows a check; off, it is outlined
/// (#466). Pressing it, or Space or Enter on it, flips it.
pub(crate) fn toggle_chip<'a>(label: &'a str, on: bool, message: Message) -> El<'a> {
    // No empty slot when off: it would still take its share of the gap.
    let mut content = Row::new().spacing(sp::S4).align_y(Center);
    if on {
        content = content.push(icon(Icon::Check, icon_size::SM, ON_CHOSEN));
    }
    let content = content.push(text(label).size(text_size::CAPTION).font(semibold()));
    option_button(
        content,
        on,
        [sp::S4, sp::S10],
        format!("toggle:{label}"),
        message,
    )
    .into()
}

/// The Save button of a field: filled when there is a change to save, flat
/// and grey (and not clickable) when there is none.
fn save_button<'a>(dirty: bool, message: Message) -> El<'a> {
    button(text("Save").size(text_size::LABEL).font(bold()))
        .padding(sp::BUTTON)
        .style(solid(VIOLET))
        .on_press_maybe(dirty.then_some(message))
        .into()
}

/// Widths on the Project page: a repo's name box, the room for "Saved"
/// beside a field, and a repo's worker limit.
const REPO_NAME_W: f32 = 180.0;
/// The page list on the left of Settings, and the most a page may take.
const SETTINGS_NAV_W: f32 = 210.0;
const SETTINGS_W: f32 = 760.0;
const SAVED_W: f32 = 72.0;
const LIMIT_W: f32 = 120.0;

/// The knob of an on / off switch.
const KNOB: f32 = 14.0;

/// An on / off switch: a track with a knob that sits at the end that is
/// chosen, and the word next to it. On is filled like a chosen option.
fn switch<'a>(on: bool, message: Message) -> El<'a> {
    labelled_switch(if on { "On" } else { "Off" }, on, message)
}

/// A switch with its own words, such as "Show on board".
fn labelled_switch<'a>(label: &'a str, on: bool, message: Message) -> El<'a> {
    let knob = container(Space::new().width(KNOB).height(KNOB)).style(switch_knob(on));
    let track = container(knob)
        .width(KNOB * 2.0 + sp::S10)
        .height(KNOB + sp::S8)
        .padding(sp::S4)
        .align_x(if on {
            iced::alignment::Horizontal::Right
        } else {
            iced::alignment::Horizontal::Left
        })
        .style(switch_track(on));
    button(
        row![
            track,
            text(label)
                .size(text_size::LABEL)
                .font(semibold())
                .color(if on { TEXT } else { MUTED })
        ]
        .spacing(sp::S8)
        .align_y(Center),
    )
    .padding([sp::S6, sp::S10])
    .style(ghost(false))
    .on_press(message)
    .into()
}

/// A control with "Saved" beside it, for a row that saves by itself.
fn saved_row<'a>(settings: &Settings, which: Setting, control: El<'a>) -> El<'a> {
    row![saved_note(settings, Saved::Row(which)), control]
        .spacing(sp::S8)
        .align_y(Center)
        .into()
}

/// The place for "Saved" beside a field. It always takes its room, so the
/// page does not move when the word comes and goes.
fn saved_note<'a>(settings: &Settings, which: Saved) -> El<'a> {
    container(if settings.saved == Some(which) {
        fact(Icon::CheckCircle, "Saved".into(), GREEN)
    } else {
        Space::new().into()
    })
    .width(SAVED_W)
    .height(sp::S24)
    .align_y(Center)
    .into()
}

fn section<'a>(title: &'a str) -> El<'a> {
    text(title).size(SMALL).font(semibold()).color(MUTED).into()
}

/// One page of the settings. The command palette lists them too.
pub(crate) struct SettingsPage {
    pub icon: Icon,
    pub name: &'static str,
    /// One plain line under the title: what is on the page.
    pub about: &'static str,
    /// The page applies to every project, not only the open one.
    pub everywhere: bool,
}

pub(crate) const PAGE_PROJECT: usize = 0;
pub(crate) const PAGE_TEAM: usize = 1;
pub(crate) const PAGE_BOARD: usize = 2;
pub(crate) const PAGE_PERMISSIONS: usize = 3;
pub(crate) const PAGE_SPEED: usize = 4;
pub(crate) const PAGE_APP: usize = 5;

/// The pages, in the order of the list on the left: the pages of the open
/// project first, then the one for all projects.
pub(crate) const SETTINGS_PAGES: [SettingsPage; 6] = [
    SettingsPage {
        icon: Icon::Folder,
        name: "Project",
        about: "Its name, its repos, how much runs at once and the disk space it uses.",
        everywhere: false,
    },
    SettingsPage {
        icon: Icon::Cpu,
        name: "Team",
        about: "Which models plan, which do the tasks and which review them.",
        everywhere: false,
    },
    SettingsPage {
        icon: Icon::Grid,
        name: "Board",
        about: "The columns of this project's boards.",
        everywhere: false,
    },
    SettingsPage {
        icon: Icon::CheckCircle,
        name: "Permissions",
        about: "What agents may do on your computer.",
        everywhere: false,
    },
    SettingsPage {
        icon: Icon::Clock,
        name: "Speed",
        about: "Faster replies, quicker new workers, and how long each task took.",
        everywhere: false,
    },
    SettingsPage {
        icon: Icon::Settings,
        name: "App",
        about: "How Sugento looks, its updates, your plan usage and access from other apps.",
        everywhere: true,
    },
];

/// Every setting that is always shown, by the page it is on. A setting
/// has one home: the tests check each one is drawn on its page and on no
/// other, and the command palette finds it by its name.
pub(crate) const SETTINGS_ROWS: [(usize, &str); 31] = [
    (PAGE_PROJECT, "Name"),
    (PAGE_PROJECT, "Decisions"),
    (PAGE_PROJECT, words::PROJECT_GOAL),
    (PAGE_PROJECT, words::DECISIONS_MADE),
    (PAGE_PROJECT, "Add a repo"),
    (PAGE_PROJECT, "Workers at the same time, whole project"),
    (PAGE_PROJECT, "Orchestrator checks the team leads"),
    (PAGE_PROJECT, "Team leads check their workers"),
    (PAGE_PROJECT, "Quiet minutes before a worker is nudged"),
    (PAGE_PROJECT, "STORAGE"),
    (PAGE_PROJECT, "Old work folders"),
    (PAGE_PROJECT, words::FREE_UP),
    (PAGE_PROJECT, "Remove this project"),
    (PAGE_TEAM, "Orchestrator and team leads"),
    (PAGE_TEAM, "Worker models"),
    (PAGE_TEAM, "Reviewer"),
    (PAGE_TEAM, "Progress report to you"),
    (PAGE_TEAM, "Self-fix tries"),
    (PAGE_BOARD, "Columns"),
    (PAGE_PERMISSIONS, "Full access"),
    (PAGE_SPEED, words::FASTER_REPLIES),
    (PAGE_SPEED, "Copy built files"),
    (PAGE_SPEED, "Also copy from other workers"),
    (PAGE_SPEED, "Time per task"),
    (PAGE_APP, "Zoom"),
    (PAGE_APP, words::BOARD_ZOOM),
    (PAGE_APP, "Reduce motion"),
    (PAGE_APP, "You are"),
    (PAGE_APP, "Updates"),
    (PAGE_APP, "Subscription usage"),
    (PAGE_APP, "Outside access"),
];

/// Shows switches that are only for testing the app, such as the old
/// chat view. Set `SUGENTO_DEBUG` to see them.
fn debug_settings() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("SUGENTO_DEBUG").is_some());
    *ON
}

/// The project brief: the goal and the decisions every chat is told. What
/// the user types shows until it is saved; before that, the project's own.
fn brief_group<'a>(settings: &'a Settings, project: &'a Project) -> El<'a> {
    let goal = settings.brief.goal.as_deref().unwrap_or(&project.goal);
    let goal_row = row![
        container(text_field(words::GOAL_HINT, goal, Message::BriefGoal)).width(Fill),
        save_button(settings.brief.goal_dirty(project), Message::SaveGoal),
        saved_note(settings, Saved::Goal),
    ]
    .spacing(sp::S8)
    .align_y(Center);
    let lines = settings
        .brief
        .decisions
        .as_ref()
        .map_or(&project.decisions, |draft| &draft.lines);
    let mut list = Column::new().spacing(sp::S8);
    if lines.is_empty() {
        list = list.push(
            text(words::NO_DECISIONS)
                .size(text_size::CAPTION)
                .color(MUTED),
        );
    }
    for (at, line) in lines.iter().enumerate() {
        list = list.push(
            row![
                container(text_field("", line, move |value| Message::BriefDecision(
                    at, value
                )))
                .width(Fill),
                icon_button(Icon::Close, Message::BriefRemove(at)),
            ]
            .spacing(sp::S8)
            .align_y(Center),
        );
    }
    let changed = settings.brief.decisions_dirty();
    list = list.push(
        row![
            save_button(changed, Message::SaveDecisions),
            saved_note(settings, Saved::Decisions),
        ]
        .spacing(sp::S8)
        .align_y(Center),
    );
    settings_group(
        words::PROJECT_BRIEF,
        vec![
            field(words::PROJECT_GOAL, words::GOAL_HELP, goal_row.into()),
            field(words::DECISIONS_MADE, words::DECISIONS_HELP, list.into()),
        ],
    )
}

/// A heading over a group of rows.
fn settings_group<'a>(title: &'a str, items: Vec<El<'a>>) -> El<'a> {
    column![section(title), rows(items)].spacing(sp::S8).into()
}

/// How many workers one repo's team lead may run at once: an explicit
/// Auto choice, or a number from 1 up.
fn worker_limit<'a>(index: usize, max_workers: usize) -> El<'a> {
    let auto = max_workers == 0;
    let number = if auto {
        "–".to_owned()
    } else {
        words::workers(max_workers)
    };
    row![
        button(
            text(words::AUTO_WORKERS)
                .size(text_size::LABEL)
                .font(semibold())
        )
        .padding(sp::BUTTON)
        .style(nav(auto))
        .on_press(Message::RepoWorkersAuto(index)),
        icon_button(Icon::Minus, Message::RepoWorkers(index, -1)),
        container(
            text(number)
                .size(text_size::LABEL)
                .font(semibold())
                .color(if auto { MUTED } else { TEXT })
        )
        .center_x(LIMIT_W),
        icon_button(Icon::Plus, Message::RepoWorkers(index, 1)),
    ]
    .spacing(sp::S6)
    .align_y(Center)
    .into()
}

/// A line of a repo block: the words on the left, the control on the right.
fn repo_line<'a>(label: &'a str, help: &'a str, control: El<'a>) -> El<'a> {
    let mut words = column![text(label).size(text_size::LABEL).color(TEXT)].spacing(sp::S2);
    if !help.is_empty() {
        words = words.push(text(help).size(text_size::CAPTION).color(MUTED));
    }
    row![words.width(Fill), control]
        .spacing(sp::S16)
        .align_y(Center)
        .into()
}

/// A repo's block on the Project page: its name and folder on top, then
/// how many workers its team lead may run, set in from the left so the
/// block reads as one.
fn repo_block<'a>(settings: &'a Settings, index: usize, repo: &'a crate::model::Repo) -> El<'a> {
    let changed = settings
        .repo_names
        .get(&repo.path)
        .is_some_and(|typed| typed.trim() != repo.name);
    // "Saved" takes the place of the button, but never while a typed name is unsaved.
    let beside: El<'a> = if !changed && settings.saved == Some(Saved::Repo(repo.path.clone())) {
        saved_note(settings, Saved::Repo(repo.path.clone()))
    } else {
        save_button(changed, Message::SaveRepoName(index))
    };
    let top = row![
        icon(Icon::Folder, icon_size::MD, MUTED),
        container(text_field(
            "Repo name",
            settings.repo_names.get(&repo.path).unwrap_or(&repo.name),
            move |name| Message::SetRepoName(index, name),
        ))
        .width(REPO_NAME_W),
        container(beside).width(SAVED_W).center_y(CONTROL_H),
        container(
            text(repo.path.display().to_string())
                .size(text_size::CAPTION)
                .color(MUTED)
                .wrapping(text::Wrapping::None)
        )
        .width(Fill)
        .clip(true),
        button(labeled(Icon::Folder, "Change folder", MUTED))
            .padding(sp::BUTTON)
            .style(ghost(true))
            .on_press(Message::ChangeFolder(index)),
    ]
    .spacing(sp::S10)
    .align_y(Center);
    let limit = repo_line(
        "Workers at the same time",
        "Auto lets the team lead pick the number for each task.",
        worker_limit(index, repo.max_workers),
    );
    column![
        top,
        container(limit).padding(Padding {
            left: icon_size::MD + sp::S10,
            ..Padding::ZERO
        })
    ]
    .spacing(sp::S12)
    .into()
}

/// A repo's block on the Speed page: what new worker folders of that repo
/// start with, so their first build is quick.
fn repo_speed<'a>(settings: &'a Settings, index: usize, repo: &'a crate::model::Repo) -> El<'a> {
    let top = row![
        icon(Icon::Folder, icon_size::MD, MUTED),
        text(&repo.name)
            .size(text_size::BODY)
            .font(semibold())
            .width(Fill),
        saved_note(settings, Saved::Repo(repo.path.clone())),
    ]
    .spacing(sp::S10)
    .align_y(Center);
    let mut inner = Column::new().spacing(sp::S12);
    inner = inner.push(repo_line(
        "Copy built files",
        "A new worker starts with a copy of the build folders of your main folder.",
        switch(!repo.seed_off, Message::RepoSeed(index)),
    ));
    inner = inner.push(repo_line(
        "Also copy from other workers",
        "Copies built files from other workers' folders too.",
        switch(repo.seed_from_workers, Message::RepoSeedWorkers(index)),
    ));
    let seed_info = settings.seed_info.get(index).cloned().unwrap_or_default();
    if seed_info.offered {
        let status = if repo.managed_seed {
            seed_info.status.clone()
        } else {
            String::new()
        };
        inner = inner.push(
            row![
                column![
                    text("App-built main for new workers")
                        .size(text_size::LABEL)
                        .color(TEXT),
                    text(status).size(text_size::CAPTION).color(MUTED),
                ]
                .spacing(sp::S2)
                .width(Fill),
                switch(repo.managed_seed, Message::RepoManagedSeed(index)),
            ]
            .spacing(sp::S16)
            .align_y(Center),
        );
        if let Some((_, consent_text)) = settings.seed_consent.as_ref().filter(|(i, _)| *i == index)
        {
            inner = inner.push(
                container(
                    column![
                        text("Let Sugento build main in the background to speed up new workers?")
                            .size(text_size::LABEL)
                            .font(semibold()),
                        text(consent_text.as_str())
                            .size(text_size::CAPTION)
                            .color(TEXT_2),
                        row![
                            button(text("Allow").size(text_size::LABEL).font(semibold()))
                                .padding(sp::BUTTON)
                                .style(solid(VIOLET))
                                .on_press(Message::ManagedSeedAllow(index)),
                            button(text("Cancel").size(text_size::LABEL))
                                .padding(sp::BUTTON)
                                .style(ghost(false))
                                .on_press(Message::ManagedSeedCancel),
                        ]
                        .spacing(sp::S8),
                    ]
                    .spacing(sp::S8),
                )
                .width(Fill)
                .padding(sp::S12)
                .style(wash(VIOLET, alpha::TINT, radius::MD)),
            );
        }
    }
    inner = inner.push(
        text("Folders to copy: folders that Git does not keep, such as node_modules or target.")
            .size(text_size::CAPTION)
            .color(MUTED),
    );
    for (at, folder) in repo.seed_folders.iter().enumerate() {
        inner = inner.push(
            row![
                text(folder.clone()).size(text_size::LABEL).width(Fill),
                icon_button(Icon::Minus, Message::SeedFolderRemove(index, at)),
            ]
            .spacing(sp::S10)
            .align_y(Center),
        );
    }
    let typed = settings.seed_typed.get(&index).cloned().unwrap_or_default();
    let can_add = !typed.trim().is_empty();
    let add = button(center(icon(Icon::Plus, icon_size::MD, MUTED)))
        .width(CONTROL_H)
        .height(CONTROL_H)
        .padding(0)
        .style(ghost(true))
        .on_press_maybe(can_add.then_some(Message::SeedFolderAdd(index)));
    inner = inner.push(
        row![
            text_input("Folder, for example node_modules", &typed)
                .on_input(move |t| Message::SeedFolderTyped(index, t))
                .on_submit(Message::SeedFolderAdd(index))
                .size(text_size::LABEL)
                .padding(sp::S8)
                .style(input),
            add,
        ]
        .spacing(sp::S10)
        .align_y(Center),
    );
    column![
        top,
        container(inner).padding(Padding {
            left: icon_size::MD + sp::S10,
            ..Padding::ZERO
        })
    ]
    .spacing(sp::S12)
    .into()
}

/// The columns of the board, each with its name, order, shown and remove,
/// then the buttons that add one and go back to the standard ones.
fn columns_editor<'a>(settings: &'a Settings, project: &'a Project) -> El<'a> {
    let mut lanes = Column::new().spacing(sp::S8);
    for (index, lane) in project.columns.iter().enumerate() {
        let id = lane.id;
        let typed = settings.column_names.get(&id);
        let name = text_input(lane.kind.title(), typed.unwrap_or(&lane.name))
            .on_input(move |name| Message::LaneTitle(id, name))
            .on_submit(Message::LaneRename(id))
            .padding(sp::FIELD)
            .size(text_size::BODY)
            .style(input);
        let mut line = row![dot(column_color(lane.kind)), name]
            .spacing(sp::S8)
            .align_y(Center);
        if typed.is_some_and(|typed| typed.trim() != lane.name) {
            line = line.push(save_button(true, Message::LaneRename(id)));
        }
        // The column for merged work stays where it is and as it is.
        if lane.kind != Lane::Shipped {
            line = line
                .push(icon_button(Icon::Up, Message::LaneMove(index, -1)))
                .push(icon_button(Icon::Down, Message::LaneMove(index, 1)))
                .push(labelled_switch(
                    "Show on board",
                    lane.shown,
                    Message::LaneToggle(index),
                ))
                .push(tip(
                    icon_button(Icon::Trash, Message::LaneRemove(index)),
                    "Remove; its cards move to another column of its kind",
                ));
        }
        lanes = lanes.push(line);
    }
    let mut add = row![text("Add a column:").size(text_size::LABEL).color(MUTED)]
        .spacing(sp::S8)
        .align_y(Center);
    for kind in Lane::ALL {
        add = add.push(tip(
            button(labeled(Icon::Plus, words::column_kind(kind), MUTED))
                .padding(sp::BUTTON)
                .style(ghost(true))
                .on_press(Message::LaneAdd(kind)),
            kind.hint(),
        ));
    }
    let add = add.push(saved_note(settings, Saved::Row(Setting::Columns)));
    lanes = lanes.push(add.wrap());
    let reset_label = if settings.confirm_reset {
        "Click again: your names are lost"
    } else {
        "Back to the standard columns"
    };
    lanes
        .push(
            button(labeled(Icon::Refresh, reset_label, MUTED))
                .padding(sp::BUTTON)
                .style(ghost(true))
                .on_press(Message::LanesReset),
        )
        .into()
}

/// The old work folders row: what they take on disk and a button that
/// frees them, which asks once more first.
fn storage_row<'a>(settings: &'a Settings) -> El<'a> {
    let used = match settings.build_bytes {
        Some(Some(b)) => format!("{} of old work folders", words::disk_space(b)),
        Some(None) => "Their size is unknown: the count failed.".to_owned(),
        None => "Counting…".to_owned(),
    };
    let free_label = if settings.confirm_free {
        match settings.build_bytes {
            Some(Some(b)) => format!("Click again to delete {}", words::disk_space(b)),
            _ => "Click again to delete them".to_owned(),
        }
    } else {
        words::FREE_UP.to_owned()
    };
    let mut words = column![
        text("Old work folders").size(text_size::BODY).font(semibold()),
        text("Build folders that ended tasks left on your disk. Freeing them does not touch your code, branches or pull requests.")
            .size(text_size::CAPTION)
            .color(MUTED),
        text(used).size(text_size::LABEL).color(TEXT_2),
    ]
    .spacing(sp::S4);
    if !settings.free_note.is_empty() {
        words = words.push(
            text(settings.free_note.clone())
                .size(text_size::CAPTION)
                .color(MUTED),
        );
    }
    row![
        words.width(Fill),
        button(
            row![
                icon(Icon::Trash, icon_size::MD, MUTED),
                text(free_label).size(text_size::LABEL)
            ]
            .spacing(sp::S8)
            .align_y(Center),
        )
        .padding(sp::BUTTON)
        .style(ghost(true))
        .on_press(Message::FreeBuild),
    ]
    .spacing(sp::S24)
    .align_y(Center)
    .into()
}

/// The update row of the App page: the version, what the last look found,
/// and the button that looks again or installs.
fn update_control<'a>(app: &'a App) -> El<'a> {
    let (note, tint) = if let Some(error) = &app.update_error {
        (error.clone(), ORANGE)
    } else if let Some(release) = &app.update {
        (format!("Version {} is out", release.version), GREEN)
    } else if app.checking {
        ("Checking…".to_owned(), MUTED)
    } else if app.checked {
        ("You have the latest version".to_owned(), GREEN)
    } else {
        (String::new(), MUTED)
    };
    let action: El<'a> = match &app.update {
        Some(release) if !release.zip.is_empty() => button(
            text(if app.updating {
                "Updating…"
            } else {
                "Update and restart"
            })
            .size(text_size::LABEL)
            .font(bold()),
        )
        .padding(sp::BUTTON)
        .style(solid(VIOLET))
        .on_press_maybe((!app.updating).then_some(Message::UpdateNow))
        .into(),
        _ => button(text("Check now").size(text_size::LABEL))
            .padding(sp::BUTTON)
            .style(ghost(true))
            .on_press_maybe((!app.checking).then_some(Message::CheckUpdate))
            .into(),
    };
    row![text(note).size(text_size::CAPTION).color(tint), action]
        .spacing(sp::S12)
        .align_y(Center)
        .into()
}

/// Outside access (#130): the switch and, while it is on, the address and
/// the token to paste into the user's own tools. The token is not drawn, so
/// a shared screen does not show it; Copy puts it on the clipboard.
fn outside_access<'a>(app: &'a App, settings: &Settings) -> El<'a> {
    let switch_row = setting(
        "Outside access",
        "Trusted local tools can read all projects and cards, message the orchestrator and answer questions. Agents can run code with your project permissions. Keep the token private.",
        saved_row(
            settings,
            Setting::Outside,
            switch(app.state.outside_access, Message::ToggleOutside),
        ),
    );
    let Some(running) = &app.outside else {
        return switch_row;
    };
    let line = |label: &'a str, value: String, actions: Vec<El<'a>>| -> El<'a> {
        row![
            text(label).size(text_size::CAPTION).color(MUTED).width(64),
            text(value)
                .size(text_size::CAPTION)
                .font(iced::Font::MONOSPACE)
                .width(Fill),
        ]
        .extend(actions)
        .spacing(sp::S8)
        .align_y(Center)
        .into()
    };
    let hidden = running.masked_token();
    let new_token = button(text("Regenerate").size(text_size::LABEL))
        .padding(sp::BUTTON)
        .style(ghost(true))
        .on_press(Message::NewOutsideToken)
        .into();
    let address = running.address();
    column![
        switch_row,
        line("Address", address.clone(), vec![copy_button(&address)]),
        line(
            "Token",
            hidden,
            vec![copy_action(Message::CopyOutsideToken), new_token]
        ),
        text("Send it as the header Authorization: Bearer <token>.")
            .size(text_size::CAPTION)
            .color(MUTED),
    ]
    .spacing(sp::S8)
    .into()
}

fn settings_view<'a>(app: &'a App, settings: &'a Settings, project: &'a Project) -> El<'a> {
    // One page at a time; the list on the left moves between them.
    let page = settings.page.min(SETTINGS_PAGES.len() - 1);
    let everywhere = SETTINGS_PAGES[page].everywhere;
    // The header says whom the page is for: the open project, or all.
    let header = bar(row![
        icon_button(Icon::Back, Message::CloseSettings),
        text("Settings").size(text_size::SUBHEAD).font(bold()),
        text(if everywhere {
            words::ALL_PROJECTS
        } else {
            project.name.as_str()
        })
        .size(text_size::LABEL)
        .color(MUTED),
    ]
    .spacing(sp::S12)
    .align_y(Center));

    // The pages of the open project under its name, then the one for all.
    let mut nav = Column::new().spacing(sp::S4).width(SETTINGS_NAV_W);
    for (index, entry) in SETTINGS_PAGES.iter().enumerate() {
        let first = index == 0 || entry.everywhere != SETTINGS_PAGES[index - 1].everywhere;
        if first {
            let title = if entry.everywhere {
                words::ALL_PROJECTS
            } else {
                project.name.as_str()
            };
            nav = nav.push(
                container(
                    text(title)
                        .size(SMALL)
                        .font(semibold())
                        .color(MUTED)
                        .wrapping(text::Wrapping::None),
                )
                .clip(true)
                .padding(Padding {
                    top: if index == 0 { 0.0 } else { sp::S16 },
                    bottom: sp::S4,
                    left: sp::S12,
                    right: 0.0,
                }),
            );
        }
        let on = index == page;
        nav = nav.push(
            button(labeled(
                entry.icon,
                entry.name,
                if on { CHOSEN_INK } else { MUTED },
            ))
            .width(Fill)
            .padding([sp::S8, sp::S12])
            .style(crate::style::nav(on))
            .on_press(Message::SettingsPage(index)),
        );
    }

    // Each page is a few groups of rows under plain headings.
    let body: Vec<El<'a>> = match page {
        PAGE_PROJECT => {
            let delete_label = if settings.confirm_delete {
                "Click again to remove"
            } else {
                "Remove project"
            };
            let mut repos: Vec<El<'a>> = project
                .repos
                .iter()
                .enumerate()
                .map(|(index, repo)| repo_block(settings, index, repo))
                .collect();
            repos.push(
                row![
                    button(labeled(Icon::Plus, "Add a repo", MUTED))
                        .padding(sp::BUTTON)
                        .style(ghost(true))
                        .on_press(Message::AddRepo),
                    text("Each repo has its own team lead and board.")
                        .size(text_size::CAPTION)
                        .color(MUTED),
                ]
                .spacing(sp::S12)
                .align_y(Center)
                .into(),
            );
            vec![
                settings_group(
                    "GENERAL",
                    vec![
                        setting(
                            "Name",
                            "How this project is called in the list on the left.",
                            row![
                                container(text_field(
                                    "My product",
                                    &settings.name,
                                    Message::SetName
                                ))
                                .width(crate::style::PROJECT_NAME_W),
                                save_button(
                                    settings.name.trim() != project.name,
                                    Message::SaveSettings
                                ),
                                saved_note(settings, Saved::Name),
                            ]
                            .spacing(sp::S8)
                            .align_y(Center)
                            .into(),
                        ),
                        setting(
                            "Decisions",
                            "Ask me: agents bring decisions to you. Autopilot: they decide, review and merge by themselves, and ask only before something that cannot be undone.",
                            saved_row(settings, Setting::Mode, mode_picker(project.mode)),
                        ),
                    ],
                ),
                brief_group(settings, project),
                settings_group("REPOS", repos),
                settings_group(
                    "WORKERS AND CHECKS",
                    vec![
                        setting(
                            "Workers at the same time, whole project",
                            "The top limit for all repos together. The orchestrator and team leads are not counted and never wait. A lower number is gentler on your usage limits.",
                            saved_row(settings, Setting::Parallel, stepper(project.max_running.to_string(), Message::Parallel)),
                        ),
                        setting(
                            "Orchestrator checks the team leads",
                            "Every this many minutes. Sugento looks first, which costs nothing, and asks the orchestrator only when something needs doing. 0 turns it off.",
                            saved_row(settings, Setting::ChiefCheck, stepper(project.chief_check_minutes.to_string(), Message::ChiefCheck)),
                        ),
                        setting(
                            "Team leads check their workers",
                            "Every this many minutes, in the same way. 0 turns it off.",
                            saved_row(settings, Setting::LeadCheck, stepper(project.lead_check_minutes.to_string(), Message::LeadCheck)),
                        ),
                        setting(
                            "Quiet minutes before a worker is nudged",
                            "A worker with an unfinished task that sits idle this long is reminded. A worker that stays lost is passed up, one step per this many minutes: team lead, orchestrator, you. A worker you stopped is never nudged.",
                            saved_row(settings, Setting::QuietMinutes, stepper(project.quiet_minutes.to_string(), Message::QuietMinutes)),
                        ),
                    ],
                ),
                settings_group("STORAGE", vec![storage_row(settings)]),
                settings_group(
                    "REMOVE",
                    vec![setting(
                        "Remove this project",
                        "Removes it from Sugento only. Your repos, branches and pull requests are not touched.",
                        button(labeled(Icon::Trash, delete_label, INK))
                            .padding(sp::BUTTON)
                            .style(solid(RED))
                            .on_press(Message::DeleteProject)
                            .into(),
                    )],
                ),
            ]
        }
        PAGE_TEAM => {
            let team: Vec<String> = std::iter::once(&*settings.chief)
                .chain(settings.workers.split(','))
                .map(|m| m.trim().to_owned())
                .collect();
            let chief_chips = model_picker(
                app,
                vec![settings.chief.trim().to_owned()],
                &team,
                Message::PickChief,
            );
            let picked: Vec<&str> = settings.workers.split(',').map(str::trim).collect();
            let worker_chips = model_picker(
                app,
                picked.iter().map(|s| s.to_string()).collect(),
                &team,
                Message::ToggleWorker,
            );
            vec![
                settings_group(
                    "MODELS",
                    vec![
                        field(
                            "Orchestrator and team leads",
                            "Team leads follow the orchestrator unless you choose another model in their popup.",
                            row![chief_chips, saved_note(settings, Saved::Chief)]
                                .spacing(sp::S8)
                                .align_y(Center)
                                .into(),
                        ),
                        field(
                            "Worker models",
                            "Pick one or more, from any company. Team leads choose one per task.",
                            row![worker_chips, saved_note(settings, Saved::Workers)]
                                .spacing(sp::S8)
                                .align_y(Center)
                                .into(),
                        ),
                        field(
                            "Reviewer",
                            "The model that reviews pull requests. Automatic takes the cheapest worker model that did not write the code.",
                            row![reviewer_chips(project), saved_note(settings, Saved::Reviewer)]
                                .spacing(sp::S8)
                                .align_y(Center)
                                .into(),
                        ),
                    ],
                ),
                settings_group(
                    "WHILE WORK RUNS",
                    vec![
                        setting(
                            "Progress report to you",
                            "In Autopilot, a short report on General every this many minutes while work runs, and after merges. Sugento builds it from the board, so it costs nothing. 0 turns it off.",
                            saved_row(settings, Setting::Report, stepper(project.report_minutes.to_string(), Message::ReportEvery)),
                        ),
                        setting(
                            "Self-fix tries",
                            "How often a worker fixes failing checks or review comments by itself before the card becomes your call.",
                            saved_row(settings, Setting::FixTries, stepper(project.max_fix.to_string(), Message::FixTries)),
                        ),
                    ],
                ),
            ]
        }
        PAGE_BOARD => vec![rows(vec![field(
            "Columns",
            "Rename them, change their order with the arrows, and hide the ones you do not need. Shipped keeps the last merged cards of each repo.",
            columns_editor(settings, project),
        )])],
        PAGE_PERMISSIONS => vec![rows(
            std::iter::once(setting(
                "Full access",
                "Off: agents may read and change files, and use Git and GitHub. On: they may run any command, which they need to run your tests.",
                saved_row(settings, Setting::Access, switch(project.full_access, Message::ToggleAccess)),
            ))
            .chain(app.has_tools().then(|| {
                setting(
                    "Project tools for workers",
                    "On: a worker with full access also gets the MCP servers of its repo's `.mcp.json`, after you approve the file. The orchestrator and team leads never do, and nobody gets your own servers.",
                    saved_row(settings, Setting::Tools, switch(!project.sugento_tools_only, Message::ToggleProjectTools)),
                )
            }))
            .collect(),
        )],
        PAGE_SPEED => {
            let mut body = vec![
                settings_group(
                    "REPLIES",
                    vec![setting(
                        words::FASTER_REPLIES,
                        "On: Claude and Codex agents keep one process open and answer sooner. Off: a new process for each message. Any problem falls back to the usual way.",
                        saved_row(settings, Setting::Live, switch(project.live_session, Message::ToggleLiveSession)),
                    )],
                ),
                settings_group(
                    "NEW WORKERS",
                    project
                        .repos
                        .iter()
                        .enumerate()
                        .map(|(index, repo)| repo_speed(settings, index, repo))
                        .collect(),
                ),
            ];
            // The legend explains the table, so it shows only with one.
            let measured = project.cards.iter().any(|c| c.metrics.measured());
            let mut times = column![metrics_table(project)].spacing(sp::S12);
            if measured {
                times = times.push(
                    text("Message: waiting to start, for a message or for you. Review: waiting for review or merge. A + after tokens means some replies gave no count, so the real number is higher. Team leads and the orchestrator are not counted.")
                        .size(text_size::CAPTION)
                        .color(MUTED),
                );
            }
            body.push(settings_group(
                "TASKS",
                vec![field(
                    "Time per task",
                    "How long each task took and how many tokens it used, from start to merged.",
                    times.into(),
                )],
            ));
            body
        }
        _ => {
            let look = vec![
                setting(
                    "Zoom",
                    "Makes the whole app smaller or bigger. Also: Ctrl with plus or minus.",
                    saved_row(
                        settings,
                        Setting::Zoom,
                        stepper(
                            format!("{}%", (app.state.scale * 100.0).round()),
                            Message::Zoom,
                        ),
                    ),
                ),
                setting(
                    words::BOARD_ZOOM,
                    "Makes the boards smaller or bigger. Also: Ctrl and the mouse wheel over the board.",
                    saved_row(
                        settings,
                        Setting::BoardZoom,
                        stepper(
                            format!("{}%", (app.state.board_zoom * 100.0).round()),
                            Message::BoardZoom,
                        ),
                    ),
                ),
                setting(
                    "Reduce motion",
                    "On: cards and columns appear, move and go at once, without animation.",
                    saved_row(
                        settings,
                        Setting::Motion,
                        switch(app.state.reduce_motion, Message::ToggleMotion),
                    ),
                ),
                setting(
                    "You are",
                    "Sets the words on the boards. The orchestrator can judge it from how you write.",
                    saved_row(
                        settings,
                        Setting::Profile,
                        profile_picker(app.state.profile.unwrap_or_default()),
                    ),
                ),
            ];
            let mut body = vec![settings_group("LOOK", look)];
            body.push(settings_group(
                "UPDATES AND PLANS",
                vec![
                    setting(
                        "Updates",
                        concat!(
                            "You have Sugento ",
                            env!("CARGO_PKG_VERSION"),
                            ". The app looks for a new version when it starts and every six hours, and installs it on one click."
                        ),
                        update_control(app),
                    ),
                    setting(
                        "Subscription usage",
                        "Shows in the sidebar how full your Claude and Codex plans are. For this, Sugento reads each tool's sign-in file on this computer and asks only that tool's own service.",
                        saved_row(settings, Setting::Usage, switch(app.state.show_usage, Message::ToggleUsage)),
                    ),
                ],
            ));
            body.push(settings_group(
                "OTHER APPS",
                vec![outside_access(app, settings)],
            ));
            // An internal switch: shown only for testing, or to turn it
            // back off when it is on.
            if debug_settings() || app.state.old_chat {
                body.push(settings_group(
                    "TESTING",
                    vec![setting(
                        "Use the old chat view",
                        "The chat as it looked before the rebuild. It will be removed in a later release.",
                        saved_row(settings, Setting::OldChat, switch(app.state.old_chat, Message::ToggleOldChat)),
                    )],
                ));
            }
            body
        }
    };
    let mut content = column![
        column![
            text(SETTINGS_PAGES[page].name)
                .size(text_size::PAGE)
                .font(bold()),
            text(SETTINGS_PAGES[page].about)
                .size(text_size::BODY)
                .color(MUTED)
        ]
        .spacing(sp::S6),
    ]
    .spacing(sp::S24)
    .max_width(SETTINGS_W);
    if let Some(error) = &settings.error {
        content = content.push(text(error).size(text_size::CAPTION).color(RED));
    }
    let content = content.push(Column::with_children(body).spacing(sp::S24));

    column![
        header,
        hline(),
        row![
            scrollable(container(nav).padding(sp::S16)).height(Fill),
            vline(),
            scrollable(container(content).padding([sp::S28, sp::S32]).width(Fill))
                .width(Fill)
                .height(Fill)
        ]
        .height(Fill)
    ]
    .width(Fill)
    .height(Fill)
    .into()
}

/// One model on offer.
struct Offer {
    /// The text Sugento stores.
    spec: &'static str,
    /// What it is good at, in a few words. No tool gets speed or cost dots,
    /// so every row reads the same.
    about: &'static str,
}

const fn offer(spec: &'static str, about: &'static str) -> Offer {
    Offer { spec, about }
}

/// Every model on offer, grouped by tool: (tool key, company, models).
const CATALOG: [(&str, Provider, &[Offer]); 3] = [
    (
        "claude",
        Provider::Claude,
        &[
            offer("claude:fable", "Most powerful; best for planning"),
            offer("claude:opus", "Deep reasoning for hard problems"),
            offer("claude:sonnet", "Best for everyday tasks"),
            offer("claude:haiku", "Fastest and cheapest"),
        ],
    ),
    (
        "codex",
        Provider::Codex,
        // Visible GPT entries from `codex debug models` (codex-cli 0.172.0).
        &[
            offer("codex", "The model your Codex is set to"),
            offer("codex:gpt-6.3-astra", "Most capable model"),
            offer(
                "codex:gpt-6.2-astra",
                "Complex coding and professional work",
            ),
            offer("codex:gpt-6.2-sol", "Fast coding and everyday work"),
            offer("codex:gpt-6.1-terra", "Visual tasks and computer use"),
            offer("codex:gpt-6.1-sol", "Coding and everyday work"),
            offer("codex:gpt-6-astra", "Complex coding and professional work"),
            offer("codex:gpt-6-sol", "Legacy model for everyday work"),
            offer("codex:gpt-6-luna", "Fast and affordable for simpler tasks"),
            offer("codex:gpt-5.6-luna", "Fast legacy model for simpler tasks"),
        ],
    ),
    (
        "gemini",
        Provider::Gemini,
        &[
            offer("gemini:pro", "Most capable"),
            offer("gemini:flash", "Fast and cheap"),
        ],
    ),
];

#[cfg(test)]
pub(crate) fn codex_specs() -> Vec<&'static str> {
    let (_, _, offers) = CATALOG
        .iter()
        .find(|(_, provider, _)| *provider == Provider::Codex)
        .unwrap();
    offers.iter().map(|offer| offer.spec).collect()
}

/// One model of the recommended team, in a plain box: it is a summary, not
/// a choice, so it does not take the chosen look.
fn team_chip<'a>(spec: &ModelSpec) -> El<'a> {
    let padding = if brand(spec.provider) == Brand::OpenAi {
        [sp::S8, sp::S10]
    } else {
        sp::BUTTON_SM
    };
    container(model_chip(spec, text_size::LABEL))
        .padding(padding)
        .style(panel(CARD, LINE, radius::MD))
        .into()
}

/// A model picker: every model of every tool in one list, so a mix of
/// companies shows at once. A picked model is a tinted row with a check
/// mark. The caller decides whether a second click removes it (workers)
/// or replaces the single selection (orchestrator and leads).
fn model_picker<'a>(
    app: &'a App,
    picked: Vec<String>,
    // Every model of the team: those not in the catalog were typed in an
    // older version, and are listed too.
    team: &[String],
    pick: impl Fn(String) -> Message + Copy,
) -> El<'a> {
    let chosen: Vec<(String, ModelSpec)> = picked
        .iter()
        .filter_map(|p| ModelSpec::parse(p).map(|spec| (p.clone(), spec)))
        .collect();

    let words = app.model_search.trim().to_lowercase();
    let search = row![
        icon(Icon::Search, icon_size::SM, MUTED),
        text_input("Search models…", &app.model_search)
            .on_input(Message::ModelSearch)
            .padding(sp::S4)
            .size(text_size::LABEL)
            .style(|theme, status| {
                let mut look = input(theme, status);
                look.background = iced::Background::Color(Color::TRANSPARENT);
                look.border = iced::Border::default();
                look
            }),
    ]
    .spacing(sp::S8)
    .align_y(Center);

    let mut models = Column::new().spacing(sp::S2).width(Fill);
    let mut shown = 0;
    for (key, provider, offers) in CATALOG.iter() {
        let tool = app.tools.iter().find(|t| t.key == *key);
        let usable = tool.is_some_and(|t| t.state.ready());
        let found: Vec<(ModelSpec, &str)> = listed(*provider, offers, team)
            .into_iter()
            .filter(|(spec, ..)| {
                words.is_empty()
                    || words::full_model(spec).to_lowercase().contains(&words)
                    || spec.label().to_lowercase().contains(&words)
            })
            .collect();
        if found.is_empty() {
            continue;
        }
        // A tool that cannot be used stays in the list and says what to do.
        let missing = tool.map(words::tool_warning).unwrap_or_default();
        models = models.push(
            container(
                row![
                    provider_mark(*provider, mark::PICKER),
                    text(words::tool(*provider))
                        .size(text_size::LABEL)
                        .font(bold()),
                    text(missing)
                        .size(text_size::CAPTION)
                        .color(ORANGE)
                        .width(Fill),
                ]
                .spacing(sp::S8)
                .align_y(Center),
            )
            .padding([sp::S6, sp::S10]),
        );
        for (spec, about) in found {
            shown += 1;
            let current = chosen.iter().find(|(_, c)| c.same_model(&spec));
            let on = current.is_some();
            let mut face = row![
                text(words::model(&spec))
                    .size(text_size::BODY)
                    .font(bold())
                    .color(if usable { TEXT } else { MUTED })
                    .width(110),
                text(about)
                    .size(text_size::CAPTION)
                    .color(MUTED)
                    .width(Fill),
            ]
            .spacing(sp::S10)
            .align_y(Center);
            face = face.push(
                container(if on {
                    icon(Icon::CheckCircle, icon_size::MD, CHOSEN_INK)
                } else {
                    Space::new().into()
                })
                .width(15),
            );
            // A second click on a worker model drops it; the orchestrator's
            // model is only ever replaced.
            let clicked = match current {
                Some((stored, _)) => stored.clone(),
                None => spec.label(),
            };
            models = models.push(
                button(face)
                    .width(Fill)
                    .padding(Padding {
                        left: sp::S36,
                        ..Padding::from([sp::S8, sp::S10])
                    })
                    .style(nav(on))
                    .on_press_maybe((usable || on).then(|| pick(clicked))),
            );
            // Gemini has no effort setting.
            if let Some((_, current)) = current
                && *provider != Provider::Gemini
            {
                models = models.push(effort_row(current, pick));
            }
        }
    }
    if shown == 0 {
        models = models.push(
            container(
                text("No model matches.")
                    .size(text_size::CAPTION)
                    .color(MUTED),
            )
            .padding([sp::S10, sp::S10]),
        );
    }
    let mut picker = Column::new().spacing(sp::S10);
    if chosen.is_empty() {
        picker = picker.push(
            text("Nothing picked yet. Pick a model below.")
                .size(text_size::CAPTION)
                .color(ORANGE),
        );
    }
    picker
        .push(
            container(column![
                container(search).padding([sp::S6, sp::S12]),
                hline(),
                container(models).padding(sp::S6),
            ])
            .width(Fill)
            .style(panel(BG, LINE, radius::LG)),
        )
        .into()
}

/// Use the same copyable fixes here as on the Tools step.
fn team_problems<'a>(app: &'a App, form: &Form) -> Vec<&'a Tool> {
    let mut found: Vec<&Tool> = Vec::new();
    let picked = std::iter::once(form.chief.trim()).chain(form.workers.split(',').map(str::trim));
    for spec in picked.filter_map(ModelSpec::parse) {
        let Some((key, ..)) = CATALOG.iter().find(|(_, p, _)| *p == spec.provider) else {
            continue;
        };
        if let Some(tool) = app.tools.iter().find(|t| t.key == *key)
            && matches!(tool.state, ToolState::Missing | ToolState::SignedOut)
            && !found.iter().any(|t| t.key == tool.key)
        {
            found.push(tool);
        }
    }
    found
}

/// What a tool's group lists: the catalog, then the team's other models of
/// that tool, as (model, what it is good at).
fn listed(
    provider: Provider,
    offers: &'static [Offer],
    team: &[String],
) -> Vec<(ModelSpec, &'static str)> {
    let mut list: Vec<(ModelSpec, &'static str)> = offers
        .iter()
        .filter_map(|o| Some((ModelSpec::parse(o.spec)?, o.about)))
        .collect();
    for spec in team.iter().filter_map(|raw| ModelSpec::parse(raw)) {
        if spec.provider == provider && !list.iter().any(|(known, ..)| known.same_model(&spec)) {
            let plain = ModelSpec {
                effort: String::new(),
                ..spec
            };
            list.push((plain, "Added by hand earlier"));
        }
    }
    list
}

/// How hard the picked model thinks. "Default" leaves it to the tool.
fn effort_row<'a>(spec: &ModelSpec, pick: impl Fn(String) -> Message + Copy) -> El<'a> {
    let options = std::iter::once("").chain(EFFORTS).map(|effort| {
        let name = match effort {
            "" => "Default",
            "low" => "Low",
            "medium" => "Medium",
            _ => "High",
        };
        let wanted = ModelSpec {
            effort: effort.to_owned(),
            ..spec.clone()
        };
        (name.to_owned(), spec.effort == effort, pick(wanted.label()))
    });
    let line = row![
        text("Effort").size(text_size::CAPTION).color(MUTED),
        segmented(options, true),
    ]
    .spacing(sp::S8)
    .align_y(Center);
    container(line)
        .padding(Padding {
            top: sp::S2,
            bottom: sp::S6,
            left: sp::S36,
            right: sp::S10,
        })
        .into()
}

/// One chip for "Automatic" and one for each worker model.
fn reviewer_chips<'a>(project: &Project) -> El<'a> {
    let now = project.reviewer_spec.as_ref();
    let mut chips = vec![("Automatic".to_owned(), String::new(), now.is_none())];
    for spec in &project.worker_specs {
        let on = now.is_some_and(|n| n.same_model(spec));
        chips.push((chip_label(spec), spec.label(), on));
    }
    // A reviewer model dropped from the workers stays visible while in use.
    if let Some(n) = now.filter(|n| !project.worker_specs.iter().any(|w| w.same_model(n))) {
        chips.push((chip_label(n), n.label(), true));
    }
    segmented(
        chips
            .into_iter()
            .map(|(name, value, on)| (name, on, Message::ReviewerModel(value))),
        true,
    )
}

/// The four numbered steps at the top of the setup.
fn wizard_steps<'a>(current: usize) -> El<'a> {
    const NAMES: [&str; 4] = ["Tools", "Repos", "Team", "First task"];
    let mut bar = Row::new().spacing(sp::S10).align_y(Center);
    for (index, name) in NAMES.iter().enumerate() {
        let (fill, ink, label) = if index < current {
            (GREEN, INK, MUTED)
        } else if index == current {
            (VIOLET, INK, TEXT)
        } else {
            (CARD, MUTED, MUTED)
        };
        let badge = container(
            text((index + 1).to_string())
                .size(text_size::CAPTION)
                .font(bold())
                .color(ink),
        )
        .center_x(24)
        .center_y(24)
        .style(panel(fill, fill, radius::LG));
        bar = bar.push(
            button(
                row![badge, text(*name).size(text_size::LABEL).color(label)]
                    .spacing(sp::S8)
                    .align_y(Center),
            )
            .padding(sp::S4)
            .style(ghost(false))
            .on_press_maybe((index < current).then_some(Message::FormStep(index))),
        );
        if index + 1 < NAMES.len() {
            let tint = if index < current { GREEN } else { LINE };
            bar = bar.push(
                container(Space::new().width(40).height(sp::S2)).style(panel(
                    tint,
                    tint,
                    radius::XS,
                )),
            );
        }
    }
    bar.into()
}

/// One tool on the first setup step: is it there, and if not, what is
/// wrong and exactly what to do.
fn tool_row<'a>(app: &App, tool: &'a Tool) -> El<'a> {
    let tint = match &tool.state {
        ToolState::Missing if tool.required => RED,
        ToolState::Missing | ToolState::SignedOut => ORANGE,
        ToolState::Checking => MUTED,
        ToolState::Ready(_) => GREEN,
    };
    let (mark, note): (El<'a>, El<'a>) = match &tool.state {
        ToolState::Checking => (
            spinner(app, MUTED),
            text(words::CHECKING)
                .size(text_size::CAPTION)
                .color(MUTED)
                .into(),
        ),
        // The version, or the account, is there on hover.
        ToolState::Ready(detail) => {
            let said = if detail.starts_with("signed in") {
                words::SIGNED_IN
            } else {
                words::INSTALLED
            };
            (
                icon(Icon::CheckCircle, icon_size::MD, GREEN),
                tip(
                    text(said).size(text_size::CAPTION).color(GREEN),
                    detail.clone(),
                ),
            )
        }
        ToolState::SignedOut => (
            icon(Icon::Alert, icon_size::MD, tint),
            text(words::SIGNED_OUT)
                .size(text_size::CAPTION)
                .color(tint)
                .into(),
        ),
        ToolState::Missing => (
            icon(Icon::Alert, icon_size::MD, tint),
            text(words::MISSING)
                .size(text_size::CAPTION)
                .color(tint)
                .into(),
        ),
    };
    let need = if tool.required { "needed" } else { "optional" };
    let mut body = column![
        row![
            mark,
            column![
                row![
                    text(tool.name).size(text_size::BODY).font(bold()),
                    text(need).size(SMALL).color(MUTED)
                ]
                .spacing(sp::S8)
                .align_y(Center),
                text(tool.why).size(text_size::CAPTION).color(MUTED)
            ]
            .spacing(sp::S4)
            .width(Fill),
            note,
        ]
        .spacing(sp::S14)
        .align_y(Center)
    ]
    .spacing(sp::S12);
    if let Some(fix) = words::tool_fix(tool) {
        body = body.push(
            container(empty::fix(fix, tint, Vec::new())).padding(Padding {
                left: sp::S16 + sp::S14,
                ..Padding::ZERO
            }),
        );
    }
    container(body)
        .padding(sp::S14)
        .style(panel(PANEL, LINE, radius::LG))
        .into()
}

/// The guided setup of a new project, one small step at a time.
fn form_view<'a>(app: &'a App, form: &'a Form) -> El<'a> {
    let title = |head: &'a str, sub: &'a str| -> El<'a> {
        column![
            text(head).size(text_size::PAGE).font(bold()),
            text(sub).size(text_size::LABEL).color(MUTED)
        ]
        .spacing(sp::S8)
        .into()
    };
    let mut content = column![wizard_steps(form.step)]
        .spacing(sp::S24)
        .max_width(720);
    let mut next_label = "Next";

    match form.step {
        0 => {
            content = content.push(title(
                "Check your tools",
                "Sugento drives tools you already have, on the subscriptions you already pay for. You need Git, the GitHub CLI, and at least one agent tool.",
            ));
            let mut list = Column::new().spacing(sp::S8);
            for tool in &app.tools {
                list = list.push(tool_row(app, tool));
            }
            content = content.push(list);
            let checking = app.tools.iter().any(|t| t.state == ToolState::Checking);
            let failing = !checking && !setup::ready(&app.tools);
            let verdict: El<'a> = if checking {
                text(words::CHECKING)
                    .size(text_size::LABEL)
                    .color(MUTED)
                    .into()
            } else if !failing {
                fact(Icon::CheckCircle, "You are ready to go.".to_owned(), GREEN)
            } else {
                fact(Icon::Alert, words::FIX_TOOLS.to_owned(), ORANGE)
            };
            // While something fails, checking again is the next step.
            content = content.push(
                row![
                    verdict,
                    space::horizontal(),
                    empty::fix_button(Icon::Refresh, words::RECHECK, Message::CheckTools, failing)
                ]
                .align_y(Center),
            );
            if failing {
                next_label = words::CONTINUE_ANYWAY;
            }
        }
        1 => {
            content = content.push(title(
                "Pick your repos",
                "Choose the folders of the repos this project covers. Each one gets its own team lead and board.",
            ));
            let mut repos = Column::new().spacing(sp::S12);
            for (index, path) in form.repos.iter().enumerate() {
                let check = form.checks.get(index);
                let verdict: El<'a> = match (check, check.and_then(words::repo_fix)) {
                    (Some(RepoCheck::Good(name)), _) => {
                        fact(Icon::CheckCircle, format!("GitHub repo {name}"), GREEN)
                    }
                    // Not on GitHub: a warning, it can still be used.
                    (Some(RepoCheck::NoGithub), Some(fix)) => empty::fix(
                        fix,
                        ORANGE,
                        vec![empty::fix_button(
                            Icon::Refresh,
                            words::RECHECK,
                            Message::FormRecheck,
                            false,
                        )],
                    ),
                    (_, Some(fix)) => empty::fix(
                        fix,
                        RED,
                        vec![
                            empty::fix_button(
                                Icon::Folder,
                                words::PICK_AGAIN,
                                Message::FormBrowse(index),
                                true,
                            ),
                            empty::fix_button(
                                Icon::Refresh,
                                words::RECHECK,
                                Message::FormRecheck,
                                false,
                            ),
                        ],
                    ),
                    _ => Space::new().height(0).into(),
                };
                repos = repos.push(
                    column![
                        row![
                            text_field("C:\\path\\to\\repo", path, move |value| {
                                Message::FormRepo(index, value)
                            }),
                            button(labeled(Icon::Folder, "Browse", MUTED))
                                .padding(sp::BUTTON)
                                .style(ghost(true))
                                .on_press(Message::FormBrowse(index)),
                            icon_button(Icon::Close, Message::FormRemoveRepo(index)),
                        ]
                        .spacing(sp::S8)
                        .align_y(Center),
                        verdict
                    ]
                    .spacing(sp::S6),
                );
            }
            repos = repos.push(
                button(labeled(Icon::Plus, "Add another repo", MUTED))
                    .padding(sp::BUTTON)
                    .style(ghost(true))
                    .on_press(Message::FormAddRepo),
            );
            content = content.push(repos).push(field(
                "Project name",
                "Filled in from the first folder; change it if you like.",
                text_field("My product", &form.name, Message::FormName),
            ));
        }
        2 => {
            content = content.push(title(
                "Build your team",
                "Your smartest model plans and manages. Cheaper, faster models do the tasks. They can come from different tools.",
            ));
            let problems = team_problems(app, form);
            if form.show_models || !problems.is_empty() {
                if !problems.is_empty() {
                    for tool in problems {
                        content = content.push(tool_row(app, tool));
                    }
                    content = content.push(empty::fix_button(
                        Icon::Refresh,
                        words::RECHECK,
                        Message::CheckTools,
                        false,
                    ));
                }
                let team: Vec<String> = std::iter::once(&*form.chief)
                    .chain(form.workers.split(','))
                    .map(|m| m.trim().to_owned())
                    .collect();
                let chiefs = model_picker(
                    app,
                    vec![form.chief.trim().to_owned()],
                    &team,
                    Message::FormChief,
                );
                let picked: Vec<&str> = form.workers.split(',').map(str::trim).collect();
                let workers = model_picker(
                    app,
                    picked.iter().map(|s| s.to_string()).collect(),
                    &team,
                    Message::FormToggleWorker,
                );
                content = content
                    .push(field(
                        "Orchestrator and team leads",
                        "Pick one. It talks to you, writes the plan and manages the GitHub issues.",
                        chiefs.into(),
                    ))
                    .push(field(
                        "Workers",
                        "Pick one or more. Team leads choose one per task; the first is the default.",
                        workers.into(),
                    ));
            } else {
                let mut chief = Row::new().spacing(sp::S8).align_y(Center);
                if let Some(spec) = ModelSpec::parse(form.chief.trim()) {
                    chief = chief.push(team_chip(&spec));
                }
                let mut workers = Row::new().spacing(sp::S8).align_y(Center);
                for spec in form
                    .workers
                    .split(',')
                    .filter_map(|w| ModelSpec::parse(w.trim()))
                {
                    workers = workers.push(team_chip(&spec));
                }
                content = content.push(
                    container(
                        column![
                            row![
                                icon(Icon::CheckCircle, icon_size::MD, GREEN),
                                text("Recommended team").size(text_size::TITLE).font(bold())
                            ]
                            .spacing(sp::S8)
                            .align_y(Center),
                            text("A good balance of quality, speed and cost. You can change it later in Settings.")
                                .size(text_size::CAPTION)
                                .color(MUTED),
                            row![text("Plans the work").size(text_size::LABEL).color(MUTED).width(150), chief]
                                .spacing(sp::S8)
                                .align_y(Center),
                            row![text("Write the code").size(text_size::LABEL).color(MUTED).width(150), workers]
                                .spacing(sp::S8)
                                .align_y(Center),
                            button(text("Change models").size(text_size::LABEL).color(VIOLET))
                                .padding([sp::S4, 0.0])
                                .style(ghost(false))
                                .on_press(Message::FormShowModels),
                        ]
                        .spacing(sp::S10),
                    )
                    .padding(sp::S16)
                    .width(Fill)
                    .style(panel(PANEL, LINE, radius::LG)),
                );
            }
            content = content
                .push(setting(
                    "Full access",
                    "Off: agents may read and change files, and use Git and GitHub. On: they may run any command, which they need to run your tests.",
                    switch(form.full_access, Message::FormToggleAccess),
                ));
        }
        _ => {
            content = content.push(title(
                "Give the first task",
                "Say what you want in plain words. The orchestrator writes a plan, the team leads turn it into GitHub issues, and workers open the pull requests. You can also skip this and write later.",
            ));
            content = content.push(
                text_input(
                    "For example: add dark mode to the settings page",
                    &form.first,
                )
                .on_input(Message::FormFirst)
                .on_submit_maybe(
                    (!form.first.trim().is_empty()).then_some(Message::FormCreateStart),
                )
                .padding(sp::S14)
                .size(text_size::TITLE)
                .style(input),
            );
            // Nothing typed: the first idea is the one Create and start sends.
            let hint = if form.first.trim().is_empty() {
                words::DEFAULT_TASK
            } else {
                words::OTHER_TASKS
            };
            let mut ideas = column![section(hint)].spacing(sp::S8);
            for idea in words::STARTERS {
                let chosen = form.first_task() == idea;
                let (mark, tint) = if chosen {
                    (Icon::CheckCircle, ON_CHOSEN)
                } else {
                    (Icon::Chat, VIOLET)
                };
                // Outlined buttons, the chosen one filled (#466).
                ideas = ideas.push(
                    option_button(
                        row![
                            icon(mark, icon_size::SM, tint),
                            text(idea).size(text_size::LABEL)
                        ]
                        .spacing(sp::S10)
                        .align_y(Center),
                        chosen,
                        [sp::S10, sp::S12],
                        format!("starter:{idea}"),
                        Message::FormFirst(idea.to_owned()),
                    )
                    .width(Fill),
                );
            }
            content = content.push(ideas);
        }
    }

    if let Some(error) = &form.error {
        content = content.push(fact(Icon::Alert, error.clone(), RED));
    }
    let mut nav = Row::new().spacing(sp::S10).align_y(Center);
    // "Let the AI decide" is what a project gets until the user picks.
    if form.step == 3 {
        content = content.push(setting(
            "You are",
            "Sets the words on your boards. You can change it in Settings.",
            profile_picker(app.state.profile.unwrap_or_default()),
        ));
    }
    if form.step > 0 {
        nav = nav.push(
            button(labeled(Icon::Back, "Back", MUTED))
                .padding([sp::S10, sp::S16])
                .style(ghost(true))
                .on_press(Message::FormStep(form.step - 1)),
        );
    }
    nav = nav.push(
        button(text("Cancel").size(text_size::BODY))
            .padding([sp::S10, sp::S16])
            .style(ghost(false))
            .on_press(Message::FormCancel),
    );
    nav = nav.push(space::horizontal());
    // The Repos step lets you on only once its folders are fine, and says why.
    let blocked = (form.step == 1).then(|| form.repo_problem()).flatten();
    if form.step < 3 {
        // Tools that still fail make words::CONTINUE_ANYWAY the quiet choice.
        let anyway = next_label != "Next";
        if let Some(why) = &blocked {
            nav = nav.push(text(why.clone()).size(text_size::CAPTION).color(MUTED));
        }
        nav = nav.push(
            button(text(next_label).size(text_size::BODY).font(bold()))
                .padding([sp::S10, sp::S24])
                .style(move |theme, status| {
                    if anyway {
                        ghost(true)(theme, status)
                    } else {
                        solid(VIOLET)(theme, status)
                    }
                })
                .on_press_maybe(
                    blocked
                        .is_none()
                        .then_some(Message::FormStep(form.step + 1)),
                ),
        );
    } else {
        nav = nav
            .push(
                button(text(words::CREATE_ONLY).size(text_size::BODY))
                    .padding([sp::S10, sp::S16])
                    .style(ghost(false))
                    .on_press(Message::FormCreate),
            )
            .push(
                button(labeled(Icon::Send, words::CREATE_START, INK))
                    .padding([sp::S10, sp::S20])
                    .style(solid(VIOLET))
                    .on_press(Message::FormCreateStart),
            );
    }
    content = content.push(nav);
    scrollable(container(content).padding(sp::S32).center_x(Fill))
        .width(Fill)
        .height(Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Click through the real strip scroller and canvas, including the
    /// coordinate translation after scrolling to the last lead.
    fn click_lead(app: &mut App, repo: usize, scroll: bool) {
        let size = iced::Size::new(1280.0, 800.0);
        let left = app.panes().sidebar.room();
        let right = if app.state.chat_open {
            app.panes().chat.room()
        } else {
            0.0
        };
        let width = size.width - left - right;
        let project = app.project().unwrap();
        let mut team = map_view(app, project, &shown_repos(app, project));
        let drawing = team.frame(width);
        let lead = &team.leads[repo];
        let y = BAR + sp::HAIR + drawing.height * 0.78;
        let mut screen =
            iced_test::Simulator::with_size(iced::Settings::default(), size, app.view());
        let mut x = left + lead.x * team.zoom;
        if scroll {
            assert!(x > left + width);
            screen.point_at(iced::Point::new(left + 50.0, y));
            let _ = screen.simulate([iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
                delta: iced::mouse::ScrollDelta::Pixels {
                    x: -drawing.width,
                    y: 0.0,
                },
            })]);
            // Click the name, to the right of the circle.
            x += 50.0 * team.zoom - (drawing.width - width);
        }
        screen.point_at(iced::Point::new(x, y));
        let _ = screen.simulate(iced_test::simulator::click());
        let messages: Vec<_> = screen.into_messages().collect();
        for message in messages {
            assert!(!matches!(message, Message::BoardScrolled(_)));
            let _ = app.update(message);
        }
        assert_eq!(app.selected, Some(lead.id));
        assert!(app.state.chat_open);
    }

    #[test]
    fn the_repo_dropdown_keeps_long_and_duplicate_names_distinct() {
        let mut state = crate::demo::state();
        let project = &mut state.projects[0];
        project.repos[0].name = words::ALL_REPOS.to_owned();
        project.repos[1].name = "long-repository-name".repeat(10);
        project.repos[2].name = project.repos[1].name.clone();
        let choices = repo_choices(project);
        assert_eq!(choices[0].repo, None);
        for (at, choice) in choices[1..].iter().enumerate() {
            assert_eq!(choice.repo, Some(at));
            assert!(choice.label.chars().count() <= 15);
            assert_ne!(choice.label, choices[at].label);
        }
    }

    #[test]
    fn clicking_api_targets_its_board_even_when_chat_opens() {
        let mut app = crate::tests::test_app();
        app.demo = true;
        app.state = crate::demo::state();
        for (i, column) in app.state.projects[0].columns.iter_mut().enumerate() {
            column.folded = Some(i == 0);
        }
        let mut targets = Vec::new();
        for open in [true, false] {
            if !open {
                let _ = app.update(Message::TogglePane(Side::Right));
            }
            // With chat shut the project list is full width. Opening
            // chat folds the list and constrains chat to the actual room.
            let _ = app.update(Message::Resized(iced::Size::new(1280.0, 800.0)));
            assert_eq!(app.panes().sidebar == crate::layout::Pane::Rail, open);
            app.panes = [1.0, if open { 1.0 } else { 0.0 }];
            app.selected = None;
            app.board_at = app.home();
            click_lead(&mut app, 1, false);
            assert!(app.board_at.x > app.home().x + 662.0);
            assert_eq!(app.panes().sidebar, crate::layout::Pane::Rail);
            assert!(app.pane_width(Side::Right) < app.state.chat);
            assert_eq!(app.focus, None);
            targets.push(app.board_at.x);
        }
        assert_eq!(targets[0], targets[1]);
    }

    #[test]
    fn the_scrolled_strip_opens_a_hidden_eighth_board() {
        let mut app = crate::tests::test_app();
        app.demo = true;
        app.state = crate::demo::state();
        app.panes = [1.0, 1.0];
        let project = &mut app.state.projects[0];
        for repo in 3..8 {
            let mut extra = project.repos[0].clone();
            extra.name = format!("repo-{repo}");
            project.repos.push(extra);
            let mut lead = project.lead_of(0).unwrap().clone();
            lead.id = project.next();
            lead.role = Role::Lead { repo };
            project.agents.push(lead);
        }
        app.focus = Some(0);
        app.board_at.x = 950.0;
        click_lead(&mut app, 7, true);
        assert_eq!(app.focus, Some(7));
        assert_eq!(app.board_at, app.home());
    }

    #[test]
    fn the_sidebar_list_keeps_its_height_and_the_cards_give_way() {
        assert_eq!(side_layout(900.0, 300.0, 100.0), SideLayout::Pinned);
        // The margin: exactly MIN_LIST of room is not enough to pin.
        assert_eq!(side_layout(520.0, 300.0, 100.0), SideLayout::PinnedFolded);
        assert_eq!(side_layout(500.0, 300.0, 100.0), SideLayout::PinnedFolded);
        assert_eq!(side_layout(300.0, 300.0, 100.0), SideLayout::Scroll);
        // Never pins when the list would get less than MIN_LIST.
        for h in [100.0, 250.0, 400.0, 700.0, 1200.0] {
            if side_layout(h, 350.0, 80.0) != SideLayout::Scroll {
                assert!(
                    h - 350.0 >= MIN_LIST + ESTIMATE_MARGIN
                        || h - 80.0 >= MIN_LIST + ESTIMATE_MARGIN
                );
            }
        }
    }

    #[test]
    fn the_list_keeps_its_minimum_for_every_mix_of_cards() {
        // This checks the arithmetic on the estimates. A card that renders
        // taller than its estimate needs the estimate raised: check it by
        // screenshot (small window, all cards) when a card grows.
        // Every mix of cards, at every height from the smallest window up.
        for mask in 0..16u32 {
            for mcp in [0usize, 1, 3, 40] {
                for usage in [0usize, 1, 2] {
                    let c = CardsIn {
                        update: mask & 1 != 0,
                        demo: mask & 2 != 0,
                        notice: mask & 4 != 0,
                        lock_notice: false,
                        mcp: if mask & 8 != 0 { vec![mcp] } else { vec![] },
                        usage: vec![(3, true); usage],
                    };
                    let (whole, folded) = cards_estimate(&c);
                    assert!(folded <= whole);
                    for h in (0..1600).step_by(10) {
                        let h = h as f32;
                        match side_layout(h, whole, folded) {
                            SideLayout::Pinned => assert!(h - whole >= MIN_LIST + ESTIMATE_MARGIN),
                            SideLayout::PinnedFolded => {
                                assert!(h - folded >= MIN_LIST + ESTIMATE_MARGIN)
                            }
                            SideLayout::Scroll => assert!(h - folded < MIN_LIST + ESTIMATE_MARGIN),
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_tool_without_meters_shows_no_percent_when_folded() {
        let meter = |percent| crate::usage::Meter {
            label: "5h".to_owned(),
            percent,
            resets: None,
        };
        let tool = |tool, meters| crate::usage::ToolUsage {
            tool,
            plan: String::new(),
            meters,
            note: None,
        };
        let line = folded_usage(&[
            tool("Claude", vec![meter(12.0), meter(62.4)]),
            tool("Codex", vec![]),
        ]);
        assert_eq!(line, "Claude 62% · Codex");
        assert!(!line.contains("0%"));
        assert_eq!(folded_usage(&[]), "");
    }

    #[test]
    fn no_cards_means_the_list_gets_all_the_room() {
        let (whole, folded) = cards_estimate(&CardsIn::default());
        assert_eq!((whole, folded), (0.0, 0.0));
        // Zero or one project: the list needs no more than MIN_LIST.
        assert_eq!(
            side_layout(MIN_LIST + ESTIMATE_MARGIN, whole, folded),
            SideLayout::Pinned
        );
        assert_eq!(
            side_layout(MIN_LIST + ESTIMATE_MARGIN - 1.0, whole, folded),
            SideLayout::Scroll
        );
        let lone = CardsIn {
            demo: true,
            ..CardsIn::default()
        };
        let (whole, folded) = cards_estimate(&lone);
        assert_eq!(whole, folded);
        assert_eq!(
            side_layout(MIN_LIST + ESTIMATE_MARGIN + whole, whole, folded),
            SideLayout::Pinned
        );
    }

    #[test]
    fn wide_characters_count_double_and_emoji_groups_stay_whole() {
        assert_eq!(cut_cells("short", 20), "short");
        // CJK takes two cells: four of them fit in 8, five do not.
        assert_eq!(cut_cells("项目项目", 8), "项目项目");
        assert_eq!(cut_cells("项目项目项", 8), "项目项\u{2026}");
        // A family emoji joined with joiners is one group: cut before it.
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        let name = format!("ab{family}");
        assert_eq!(cut_cells(&name, 3), "ab\u{2026}");
        assert_eq!(cut_cells(&name, 4), name);
        // Arabic letters with marks are never split from their marks.
        // "مَ" is two chars but one cell, so "مَشروع" (5 cells) cuts at 4 as
        // "مَشر…", keeping the mark with its letter.
        assert_eq!(cut_cells("مَشروع", 5), "مَشروع");
        assert_eq!(cut_cells("مَشروع", 4), "مَشر\u{2026}");
    }

    #[test]
    fn long_project_names_end_in_an_ellipsis() {
        assert_eq!(cut_title("short", 20), "short");
        assert_eq!(cut_title("abcdefghij", 5), "abcd\u{2026}");
        assert_eq!(cut_title("مشروع-طويل-جدا-جدا", 6).chars().count(), 6);
    }

    #[test]
    fn an_archived_card_leaves_the_column_and_is_found_by_search() {
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let project = &mut app.state.projects[0];
        let done = project.column_of(Lane::Shipped).unwrap().id;
        let mut card = project.cards[0].clone();
        let repo = card.repo;
        (card.merged, card.kind, card.title) = (true, Lane::Shipped, "Login page".into());
        let id = card.id;
        project.cards = vec![card];
        let ids = |app: &App| -> Vec<u64> {
            let items = plain_items(app, &app.state.projects[0], &[repo], done);
            items.iter().map(|(id, _)| *id).collect()
        };
        assert_eq!(ids(&app), [id]);
        let _ = app.update(Message::ArchiveCard(id, true));
        assert_eq!(ids(&app), [ARCHIVE_ID]);
        let _ = app.update(Message::ToggleArchive(done));
        let _ = app.update(Message::ArchiveSearch(" LOGIN ".into()));
        assert_eq!(ids(&app), [ARCHIVE_ID, SEARCH_ID, id]);
        // Letters beyond ASCII match in either case too.
        app.state.projects[0].cards[0].title = "Écran de paiement, صفحة الدفع".into();
        for words in ["éCRAN", "صفحة"] {
            let _ = app.update(Message::ArchiveSearch(words.into()));
            assert_eq!(ids(&app), [ARCHIVE_ID, SEARCH_ID, id], "{words}");
        }
        let _ = app.update(Message::ArchiveSearch("checkout".into()));
        assert_eq!(ids(&app), [ARCHIVE_ID, SEARCH_ID]);
        let _ = app.update(Message::ArchiveCard(id, false));
        assert_eq!(ids(&app), [id]);
    }

    #[test]
    fn flights_need_the_title_in_both_the_lane_and_the_board_view() {
        let slot = iced::Rectangle {
            x: 100.0,
            y: 200.0,
            width: 200.0,
            height: CARD_H,
        };
        let view = iced::Rectangle::with_size(iced::Size::new(400.0, 300.0));
        let bottom = slot.y + sp::S12 + map::FLY_LINE;
        assert_eq!(visible_slot(slot, 40.0, bottom, Some(view)), Some(slot));
        assert_eq!(visible_slot(slot, 40.0, bottom, None), None);
        assert_eq!(visible_slot(slot, 40.0, bottom - 1.0, Some(view)), None);
        assert_eq!(visible_slot(slot, 215.0, 400.0, Some(view)), None);
        let short = iced::Rectangle {
            height: bottom - 1.0,
            ..view
        };
        let panned = iced::Rectangle { x: 305.0, ..view };
        for clipped in [short, panned] {
            assert_eq!(visible_slot(slot, 40.0, 400.0, Some(clipped)), None);
        }
    }

    /// #466: the spark of a merged card knows where the other cards are,
    /// measured like their own places, so its trail passes under them.
    #[test]
    fn a_rising_spark_knows_the_cards_it_passes_under() {
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        app.watch_cards();
        let project = &mut app.state.projects[0];
        let card = project
            .cards
            .iter_mut()
            .find(|c| c.kind == Lane::Working && !c.is_over())
            .unwrap();
        let (id, repo) = (card.id, card.repo);
        card.kind = Lane::Shipped;
        card.marks = Default::default();
        app.watch_cards();
        let project = app.project().unwrap();
        let (lanes, width) = columns::lanes(&app, project, &[repo], 1400.0, 1400.0, None);
        let view = iced::Rectangle::with_size(iced::Size::new(1600.0, 800.0));
        // A tall lane, so every card of the demo is in view.
        let tall = 5000.0;
        let effects = sparks(&app, project, &[repo], &lanes, width, tall, view);
        assert_eq!((effects.cheers.len(), app.cheers().len()), (1, 1));
        let own = effects.cheers[0].slot;
        // Its place is a gap now, not a card.
        assert!(effects.cards.iter().all(|b| (b.x, b.y) != (own.x, own.y)));
        let others: Vec<_> = project
            .cards
            .iter()
            .filter(|c| c.repo == repo && c.id != id)
            .filter_map(|c| {
                let column = project.column_for(c)?.id;
                slot_of(
                    &app,
                    project,
                    &[repo],
                    &lanes,
                    width,
                    tall,
                    repo,
                    column,
                    Some(c.id),
                    None,
                )
            })
            .collect();
        assert!(!others.is_empty());
        for slot in others {
            assert!(
                effects
                    .cards
                    .iter()
                    .any(|b| (b.x, b.y, b.width) == (slot.x, slot.y, slot.width)),
                "no box for the card at {slot:?}"
            );
        }
        // Nothing moves, nothing is measured.
        app.ghosts.clear();
        let project = app.project().unwrap();
        let (lanes, width) = columns::lanes(&app, project, &[repo], 1400.0, 1400.0, None);
        let still = sparks(&app, project, &[repo], &lanes, width, tall, view);
        assert!(still.cards.is_empty());
    }

    #[test]
    fn a_flight_tracks_its_lane_until_the_lane_folds() {
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let project = &mut app.state.projects[0];
        project.cards.truncate(1);
        let card = &mut project.cards[0];
        let (id, repo) = (card.id, card.repo);
        card.kind = Lane::Working;
        card.marks = Default::default();
        card.title = "مرحبا\nبالعالم ".repeat(30);
        card.design.emoji.clear();
        let from = project.column_of(Lane::Working).unwrap().id;
        app.watch_cards();
        app.state.projects[0].cards[0].kind = Lane::InReview;
        app.watch_cards();
        let view = iced::Rectangle::with_size(iced::Size::new(1600.0, 800.0));
        let flights = |app: &App| {
            let project = app.project().unwrap();
            let (lanes, width) = columns::lanes(app, project, &[repo], 1400.0, 1400.0, None);
            sparks(app, project, &[repo], &lanes, width, 500.0, view).hops
        };
        let title = flying_title(&app, id, 220.0).unwrap();
        assert!(title.starts_with("مرحبا") && title.ends_with('…'));
        assert!(!title.contains('\n'));
        let _ = app.update(Message::LaneScrolled(None, from, 200.0));
        assert_eq!(flights(&app).len(), 1);
        let _ = app.update(Message::LaneScrolled(Some(repo), from, 200.0));
        assert!(flights(&app).is_empty());
        let _ = app.update(Message::LaneScrolled(Some(repo), from, 0.0));
        assert_eq!(flights(&app).len(), 1);
        app.state.projects[0]
            .columns
            .iter_mut()
            .find(|c| c.id == from)
            .unwrap()
            .folded = Some(true);
        assert!(flights(&app).is_empty());
    }

    #[test]
    fn the_fold_button_shows_only_when_a_card_is_older() {
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let project = &mut app.state.projects[0];
        let done = project.column_of(Lane::Shipped).unwrap().id;
        let mut card = project.cards[0].clone();
        let repo = card.repo;
        (card.merged, card.kind) = (true, Lane::Shipped);
        project.cards.clear();
        for older in [0, 1] {
            let project = &mut app.state.projects[0];
            while project.cards.len() < NEWEST_SHOWN + older {
                card.id = project.cards.len() as u64 + 1;
                project.cards.push(card.clone());
            }
            let items = plain_items(&app, &app.state.projects[0], &[repo], done);
            let button = items.iter().find_map(|(_, item)| match item {
                Item::Older(count, _) => Some(*count),
                _ => None,
            });
            assert_eq!(button, (older > 0).then_some(older));
            assert_eq!(items.len(), NEWEST_SHOWN + older);
        }
    }

    #[test]
    fn a_done_column_folds_its_older_cards() {
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let project = &mut app.state.projects[0];
        let done = project.column_of(Lane::Shipped).unwrap().id;
        let repo = project.cards[0].repo;
        let mut card = project.cards[0].clone();
        (card.merged, card.kind) = (true, Lane::Shipped);
        project.cards.clear();
        for n in 1..=NEWEST_SHOWN as u64 + 2 {
            (card.id, card.updated) = (n, n);
            project.cards.push(card.clone());
        }
        let ids = |app: &App| -> Vec<u64> {
            let project = &app.state.projects[0];
            let items = plain_items(app, project, &[repo], done);
            assert_eq!(cards_in(&items), NEWEST_SHOWN + 2);
            items.iter().map(|(id, _)| *id).collect()
        };
        // Newest first, then the button.
        assert_eq!(ids(&app), [7, 6, 5, 4, 3, OLDER_ID]);
        let _ = app.update(Message::ToggleOlder(done));
        assert_eq!(ids(&app), [7, 6, 5, 4, 3, 2, 1, OLDER_ID]);
        let _ = app.update(Message::ToggleOlder(done));
        assert_eq!(ids(&app).len(), NEWEST_SHOWN + 1);
    }

    #[test]
    fn a_column_header_and_the_sidebar_count_the_cards_in_your_call() {
        let project = crate::demo::state().projects.remove(0);
        let all: Vec<usize> = (0..project.repos.len()).collect();
        let your_call = |repos: &[usize]| -> usize {
            project
                .columns
                .iter()
                .filter(|c| c.kind == Lane::NeedsYou)
                .map(|c| crate::stage::in_column(&project, repos, c.id))
                .sum()
        };
        let (whole, sidebar) = (your_call(&all), sidebar_counts(&project, None));
        assert!(whole > 0);
        assert_eq!(sidebar.0, whole);
        for &repo in &all {
            assert_eq!(sidebar_counts(&project, Some(repo)).0, your_call(&[repo]));
        }
        // Each board counts the cards it draws; together they make the
        // number in the summary row.
        let mut app = crate::tests::test_app();
        app.state = crate::demo::state();
        app.state.current = Some(0);
        for column in &project.columns {
            let mut boards = 0;
            for &repo in &all {
                let drawn = cards_in(&plain_items(&app, &project, &[repo], column.id));
                assert_eq!(
                    drawn,
                    crate::stage::in_column(&project, &[repo], column.id),
                    "{} on board {repo}",
                    column.name
                );
                boards += drawn;
            }
            assert_eq!(boards, crate::stage::in_column(&project, &all, column.id));
        }
    }

    #[test]
    fn a_failed_check_is_said_even_while_the_worker_works() {
        let project = crate::demo::state().projects.remove(0);
        let mut card = project
            .cards
            .iter()
            .find(|c| c.pr.is_some() && !c.merged && !c.closed)
            .unwrap()
            .clone();
        card.pr.as_mut().unwrap().checks_failed = 1;
        let working = crate::status::State::Working {
            step: "Pushing".to_owned(),
            quiet: None,
        };
        let worker = project.agent(card.worker);
        let (sentence, next) = verdict(&card, &working, Lane::Working, worker, 0);
        assert!(sentence.starts_with("A check failed"), "{sentence}");
        assert_eq!(next, Next::Chat);
        let failed = crate::status::State::Failed("It broke.".to_owned());
        assert_eq!(
            verdict(&card, &failed, Lane::Working, worker, 0),
            (
                "It broke. Press Retry to try again.".to_owned(),
                Next::Retry
            )
        );
    }

    /// An app on the demo's chief, and whether its chat is the old view: that
    /// one is a bare scrolling list, the new one has the chips above its list.
    fn old_view_is_shown(old_chat: bool) -> bool {
        let mut app = crate::tests::test_app();
        let project = crate::demo::state().projects.remove(0);
        app.selected = Some(project.agents[0].id);
        app.state.projects = vec![project.clone()];
        app.state.current = Some(0);
        if old_chat {
            let _ = app.update(Message::ToggleOldChat);
        }
        let chief = &project.agents[0];
        let log = chat_log(&app, &project, chief, "Orchestrator", None, Vec::new());
        log.as_widget().tag() != iced::advanced::widget::tree::Tag::stateless()
    }

    #[test]
    fn the_new_chat_view_is_the_default() {
        assert!(!old_view_is_shown(false));
    }

    #[test]
    fn the_setting_brings_back_the_old_chat_view() {
        assert!(old_view_is_shown(true));
    }

    #[test]
    fn a_long_step_title_ends_in_an_ellipsis() {
        let step = crate::card_design::Step {
            title: "Rewrite the whole checkout totals calculation".to_owned(),
            state: crate::card_design::StepState::Doing,
        };
        let line = card_design::current(&[step]);
        assert!(line.starts_with("Step 1 of 1: Rewrite"));
        assert_eq!(cut_title(&line, 24), "Step 1 of 1: Rewrite th\u{2026}");
    }

    #[test]
    fn a_long_column_title_ends_in_an_ellipsis() {
        assert_eq!(cut_title("Ready to ship", 20), "Ready to ship");
        assert_eq!(
            cut_title("Waiting for the reviewer", 12),
            "Waiting for\u{2026}"
        );
    }

    #[test]
    fn a_long_model_id_is_cut_on_its_chip() {
        let label = |raw| chip_label(&ModelSpec::parse(raw).unwrap());
        assert_eq!(label("claude:sonnet@high"), "Sonnet 5.5 · high");
        assert_eq!(
            label("codex:some-very-long-unknown-model-name@low"),
            "some-very-long-unknown-\u{2026} · low"
        );
    }

    #[test]
    fn fades_show_only_on_the_cut_side() {
        let at = |x: f32, width: f32| iced::Rectangle {
            x,
            y: 0.0,
            width,
            height: 10.0,
        };
        let view = at(100.0, 500.0);
        let hidden = iced::Vector::new(0.0, 1.0e7);
        // Board starts 40 pixels left of the view: moved onto the left edge.
        assert_eq!(fade_shift(at(60.0, FADE), view, true).x, 40.0);
        assert_eq!(fade_shift(at(100.0, FADE), view, true), hidden);
        // Board ends 200 pixels right of the view.
        assert_eq!(fade_shift(at(764.0, FADE), view, false).x, -200.0);
        assert_eq!(fade_shift(at(564.0, FADE), view, false), hidden);
    }

    /// Every card of the demo, with each worker at each stage (and idle),
    /// and the card the demo leaves in checking with every check green.
    fn popup_cases() -> Vec<Project> {
        use crate::stage::Stage;
        let base = crate::demo::state().projects.remove(0);
        let mut cases = vec![base.clone()];
        for stage in [
            Stage::Other,
            Stage::Code,
            Stage::Test,
            Stage::WaitCi,
            Stage::Push,
            Stage::OpenPr,
        ] {
            let mut project = base.clone();
            for agent in &mut project.agents {
                if matches!(agent.role, Role::Worker { .. }) {
                    agent.busy = true;
                    agent.stage = stage;
                }
            }
            project.refresh_cards();
            cases.push(project);
        }
        // What the UX review saw: the demo ticked the checks to green while
        // the card stayed in checking.
        let mut drift = base;
        for card in &mut drift.cards {
            if let Some(pr) = &mut card.pr {
                pr.checks_passed = pr.checks_total;
                pr.checks_failed = 0;
                pr.review.clear();
                card.kind = Lane::InReview;
            }
        }
        cases.push(drift);
        cases
    }

    #[test]
    fn the_popup_badge_and_status_box_agree_for_every_stage_in_the_demo() {
        let mut kinds = std::collections::BTreeSet::new();
        for project in popup_cases() {
            for card in &project.cards {
                let top = summary(&project, card);
                let column = crate::stage::shown(&project, card).expect("a drawn card");
                let what = format!("{}: {} / {}", card.title, top.badge, top.sentence);
                // The badge is the column the board draws the card in and
                // counts it in; the box takes that column's colour.
                assert_eq!(top.badge, column.name, "{what}");
                assert_eq!(top.kind, column.kind, "{what}");
                let counted = crate::stage::counts(&project, &[card.repo]);
                assert!(
                    counted
                        .iter()
                        .any(|(id, many)| *id == column.id && *many > 0),
                    "{what}"
                );
                // The words never contradict the badge.
                let good = top.sentence.contains("All checks passed")
                    || top.sentence.contains("You can merge");
                if good || top.next == Next::Merge {
                    assert_eq!(top.kind, Lane::Ready, "{what}");
                }
                if top.kind == Lane::NeedsYou {
                    assert!(
                        !top.sentence.to_lowercase().contains("nothing for you"),
                        "{what}"
                    );
                }
                let green = card.pr.as_ref().is_some_and(|pr| {
                    pr.state == "OPEN"
                        && pr.checks_failed == 0
                        && pr.review != "CHANGES_REQUESTED"
                        && pr.mergeable != "CONFLICTING"
                });
                if top.kind == Lane::Ready && green && !card.needs_user {
                    assert_eq!(top.next, Next::Merge, "{what}");
                }
                kinds.insert(format!("{:?}", top.kind));
            }
        }
        for kind in ["Working", "InReview", "NeedsYou", "Ready"] {
            assert!(kinds.contains(kind), "no case in {kind}: {kinds:?}");
        }
    }

    #[test]
    fn moving_a_card_to_ready_cannot_bypass_checks_or_review() {
        let mut project = crate::demo::state().projects.remove(0);
        let mut card = project
            .cards
            .iter()
            .find(|c| c.title == "Rate-limit the redeem endpoint")
            .unwrap()
            .clone();
        card.marks.placed = Some(crate::card_tools::Placed {
            column: project.column_of(Lane::Ready).unwrap().id,
            over: Lane::InReview,
        });
        let pr = card.pr.as_mut().unwrap();
        pr.checks_failed = 0;
        pr.checks_passed = pr.checks_total - 1;
        let top = summary(&project, &card);
        assert_eq!(top.kind, Lane::Ready);
        assert_ne!(top.next, Next::Merge);
        assert!(!top.sentence.contains("All checks passed"));
        let pr = card.pr.as_mut().unwrap();
        pr.checks_passed = pr.checks_total;
        card.review.pr = pr.number;
        card.review.running = true;
        assert_ne!(summary(&project, &card).next, Next::Merge);
        card.marks.placed = None;
        card.kind = Lane::InReview;
        let worker = project.agent_mut(card.worker).unwrap();
        worker.busy = true;
        worker.stage = crate::stage::Stage::Other;
        let top = summary(&project, &card);
        assert!(
            top.sentence.contains("Waiting for a review"),
            "{}",
            top.sentence
        );
        assert_ne!(top.next, Next::Merge);
    }

    #[test]
    fn green_checks_in_checking_are_not_shown_as_ready() {
        let project = popup_cases().pop().unwrap();
        let card = project
            .cards
            .iter()
            .find(|c| c.title == "Rate-limit the redeem endpoint")
            .unwrap();
        let top = summary(&project, card);
        assert_eq!(top.badge, "Checking");
        assert_eq!(top.kind, Lane::InReview);
        assert_ne!(top.next, Next::Merge);
        assert!(
            !top.sentence.starts_with("All checks passed"),
            "{}",
            top.sentence
        );
    }

    #[test]
    fn detail_rows_open_from_the_label_or_the_other_end() {
        use iced_test::Simulator;
        let project = crate::demo::state().projects.remove(0);
        let item = project
            .cards
            .iter()
            .find(|c| c.title == "Rate-limit the redeem endpoint")
            .unwrap();
        let pr = item.pr.as_ref().unwrap().number;
        let issue = item.issue.unwrap();
        let site = "https://github.com/acme/api";
        let size = iced::Size::new(1280.0, 1000.0);
        // Stay clear of the separate copy button on the branch row.
        let right = (size.width + CARD_POPUP_W) / 2.0 - sp::SHEET - 80.0;
        let rows = [
            ("Pull request", format!("{site}/pull/{pr}")),
            ("Checks", format!("{site}/pull/{pr}/checks")),
            ("Repo", site.to_owned()),
            ("Branch", format!("{site}/tree/{}", item.branch)),
            ("Issue", format!("{site}/issues/{issue}")),
        ];
        let press = |label: &str, at_right: bool| -> Vec<Message> {
            let view = card_popup(
                &project,
                false,
                item,
                1.0,
                1.0,
                Some("acme/api"),
                &[],
                None,
                None,
            );
            let mut screen = Simulator::with_size(iced::Settings::default(), size, view);
            if at_right {
                let y = screen.find(label).expect(label).bounds().center_y();
                screen.point_at(iced::Point::new(right, y));
                let _ = screen.simulate(iced_test::simulator::click());
            } else {
                screen.click(label).expect(label);
            }
            screen.into_messages().collect()
        };
        for (label, url) in rows {
            for at_right in [false, true] {
                let sent = press(label, at_right);
                assert!(
                    matches!(sent.as_slice(), [Message::Open(got)] if *got == url),
                    "{label} (right: {at_right}): {sent:?}"
                );
            }
        }
        // The worker's row opens its chat, wherever it is clicked.
        for at_right in [false, true] {
            let sent = press("Worker", at_right);
            assert!(
                matches!(sent.as_slice(), [Message::ChatWith(id)] if *id == item.worker),
                "{sent:?}"
            );
        }
    }

    #[test]
    fn remove_card_asks_once_before_it_removes() {
        use iced_test::Simulator;
        let project = crate::demo::state().projects.remove(0);
        let item = &project.cards[0];
        let size = iced::Size::new(1280.0, 1000.0);
        let click = |ask: Option<u64>, label: &str| -> Vec<Message> {
            let view = card_popup(&project, false, item, 1.0, 1.0, None, &[], None, ask);
            let mut screen = Simulator::with_size(iced::Settings::default(), size, view);
            screen.click(label).expect(label);
            screen.into_messages().collect()
        };
        let first = click(None, "Remove card");
        assert!(matches!(first.as_slice(), [Message::AskRemove(Some(id))] if *id == item.id));
        let sure = click(Some(item.id), "Remove");
        assert!(matches!(sure.as_slice(), [Message::DismissCard(id)] if *id == item.id));
        let keep = click(Some(item.id), "Keep");
        assert!(matches!(keep.as_slice(), [Message::AskRemove(None)]));

        let view = card_popup(&project, false, item, 1.0, 1.0, None, &[], None, None);
        let mut screen = Simulator::with_size(iced::Settings::default(), size, view);
        let original = screen.find("Remove card").unwrap().bounds().center();
        let view = card_popup(
            &project,
            false,
            item,
            1.0,
            1.0,
            None,
            &[],
            None,
            Some(item.id),
        );
        let mut screen = Simulator::with_size(iced::Settings::default(), size, view);
        screen.point_at(original);
        let _ = screen.simulate(iced_test::simulator::click());
        assert!(
            !screen
                .into_messages()
                .any(|m| matches!(m, Message::DismissCard(_)))
        );
    }
}
