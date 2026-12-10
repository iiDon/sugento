//! Everything drawn on screen: the project list, the map with its boards,
//! the chat, the card popup, the settings page and the new-project form.

use iced::widget::{
    Column, Row, Space, button, canvas, center, column, container, mouse_area, opaque, row, rule,
    scrollable, space, stack, text, text_input,
};
use iced::{Center, Color, Element, Fill, Length, Padding};

use crate::icons::{Icon, icon, logo};
use crate::map::Spinner;
use crate::map::{self, Flow, MapView, Mood, Node};
use crate::model::Provider;
use crate::model::{Agent, Card, Column as Lane, Entry, Project, Role, Who, ago};
use crate::setup::{self, RepoCheck, Tool, ToolState};
use crate::style::CLAUDE;
use crate::style::{
    BG, BLUE, CARD, GREEN, LANE, LINE, MUTED, ORANGE, PANEL, RED, TEXT, VIOLET, bold, card,
    column_color, ghost, input, line, mix, panel, solid,
};
use crate::{App, Form, Message, Settings};
use iced::widget::text::Span;
use iced::widget::{rich_text, span};

/// Every pane starts with a bar of this height, so their lines meet.
const BAR: f32 = 64.0;
const SIDEBAR: f32 = 232.0;
const CHAT: f32 = 372.0;
const PAD: f32 = 20.0;
const GAP: f32 = 20.0;
/// A board narrower than this shows its four lanes two by two.
const WIDE_BOARD: f32 = 780.0;
const MIN_BOARD: f32 = 380.0;
/// "All" shows at most this many boards side by side.
const MAX_BOARDS: usize = 3;

type El<'a> = Element<'a, Message>;

pub fn view(app: &App) -> El<'_> {
    let mut layout = row![sidebar(app), vline()].height(Fill);
    layout = match (&app.form, &app.settings, app.project()) {
        (Some(form), _, _) => layout.push(form_view(app, form)),
        (None, Some(settings), Some(project)) => layout.push(settings_view(app, settings, project)),
        (None, _, Some(project)) => layout
            .push(project_view(app, project))
            .push(vline())
            .push(chat(app, project)),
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
        Some(card_popup(
            project,
            item,
            progress,
            app.popup_github.as_deref(),
        ))
    });
    match popup {
        Some(popup) => stack![base, popup].into(),
        None => base,
    }
}

// ---------------------------------------------------------------- pieces

fn hline<'a>() -> El<'a> {
    rule::horizontal(1).style(line).into()
}

fn vline<'a>() -> El<'a> {
    rule::vertical(1).style(line).into()
}

fn dot<'a>(color: Color) -> El<'a> {
    container(Space::new().width(8).height(8))
        .style(panel(color, color, 4.0))
        .into()
}

/// A square button that shows only an icon.
fn icon_button<'a>(which: Icon, message: Message) -> El<'a> {
    button(center(icon(which, 16.0, MUTED)))
        .width(32)
        .height(32)
        .padding(0)
        .style(ghost(true))
        .on_press(message)
        .into()
}

/// A button with an icon and a label.
fn labeled<'a>(which: Icon, label: &'a str, tint: Color) -> Row<'a, Message> {
    row![icon(which, 15.0, tint), text(label).size(13)]
        .spacing(8)
        .align_y(Center)
}

/// A small rounded tag, such as a status.
fn pill<'a>(label: String, color: Color) -> El<'a> {
    container(text(label).size(11).font(bold()).color(color))
        .padding([3, 9])
        .style(panel(color.scale_alpha(0.13), color.scale_alpha(0.3), 20.0))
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

fn sidebar(app: &App) -> El<'_> {
    let brand = row![logo(24.0), text("Sugento").size(18).font(bold())]
        .spacing(10)
        .align_y(Center);

    let mut list = column![text("PROJECTS").size(11).color(MUTED)].spacing(4);
    for (index, project) in app.state.projects.iter().enumerate() {
        let active = app.form.is_none() && app.state.current == Some(index);
        let tint = if active { VIOLET } else { MUTED };
        let waiting = project
            .cards
            .iter()
            .filter(|c| c.column == Lane::NeedsYou)
            .count();
        let mut item = row![
            icon(Icon::Folder, 15.0, tint),
            text(&project.name).size(13).width(Fill)
        ]
        .spacing(10)
        .align_y(Center);
        if waiting > 0 {
            item = item.push(pill(waiting.to_string(), ORANGE));
        }
        list = list.push(
            button(item)
                .width(Fill)
                .padding([8, 10])
                .style(ghost(active))
                .on_press(Message::SelectProject(index)),
        );
    }
    list = list.push(
        button(labeled(Icon::Plus, "New project", MUTED))
            .width(Fill)
            .padding([8, 10])
            .style(ghost(false))
            .on_press(Message::NewProject),
    );

    let mut foot = Column::new().spacing(10);
    if app.is_demo() {
        foot = foot
            .push(
                text("This is a demo with sample data. Nothing runs and nothing is saved.")
                    .size(12)
                    .color(MUTED),
            )
            .push(
                button(labeled(Icon::Back, "Exit demo", Color::BLACK))
                    .width(Fill)
                    .padding([8, 10])
                    .style(solid(VIOLET))
                    .on_press(Message::ExitDemo),
            );
    }
    if let Some(notice) = &app.notice {
        foot = foot.push(text(notice).size(12).color(ORANGE));
    }
    if app.project().is_some() {
        foot = foot.push(
            button(labeled(Icon::Settings, "Settings", MUTED))
                .width(Fill)
                .padding([8, 10])
                .style(ghost(app.settings.is_some()))
                .on_press(Message::OpenSettings),
        );
    }
    let body = column![list, space::vertical(), foot].padding(12);
    container(column![bar(brand), hline(), body])
        .width(SIDEBAR)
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
            ToolState::Missing => MUTED.scale_alpha(0.5),
        };
        container(
            row![dot(tint), text(tool.name).size(12).color(MUTED)]
                .spacing(7)
                .align_y(Center),
        )
        .padding([5, 10])
        .style(panel(PANEL, LINE, 20.0))
        .into()
    }))
    .spacing(8);
    let verdict = if checking {
        text("Checking your tools…").size(12).color(MUTED)
    } else if ready {
        text("Your tools are ready.").size(12).color(GREEN)
    } else {
        text("Some tools need a fix. The setup shows you how.")
            .size(12)
            .color(ORANGE)
    };
    let content = column![
        logo(56.0),
        text("One chat. A whole team of agents.")
            .size(28)
            .font(bold()),
        text("You talk to one orchestrator. It plans the work, keeps it on GitHub as issues, and runs a team lead per repo with workers that open the pull requests.")
            .size(14)
            .color(MUTED),
        row![
            button(labeled(Icon::Plus, "Set up my first project", Color::BLACK))
                .padding([11, 18])
                .style(solid(VIOLET))
                .on_press(Message::NewProject),
            button(labeled(Icon::Eye, "Watch the demo", MUTED))
                .padding([11, 18])
                .style(ghost(true))
                .on_press(Message::StartDemo),
        ]
        .spacing(10),
        column![status, verdict].spacing(10),
    ]
    .spacing(20)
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

/// How wide one lane of a board is, and whether all four fit in one row.
fn lane_size(board_width: f32) -> (f32, bool) {
    let wide = board_width >= WIDE_BOARD;
    let per_row = if wide { 4.0 } else { 2.0 };
    // Two pixels for the frame and one for each line between lanes.
    (
        ((board_width - 2.0 - (per_row - 1.0)) / per_row).floor(),
        wide,
    )
}

fn project_view<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let count = |lane: Lane| project.cards.iter().filter(|c| c.column == lane).count();
    let running = project.agents.iter().filter(|a| a.busy).count();
    let mut stats = row![pill(
        format!(
            "{running} {} running",
            if running == 1 { "agent" } else { "agents" }
        ),
        BLUE
    )]
    .spacing(8);
    if count(Lane::NeedsYou) > 0 {
        stats = stats.push(pill(format!("{} your call", count(Lane::NeedsYou)), RED));
    }
    if count(Lane::Ready) > 0 {
        stats = stats.push(pill(format!("{} ready to ship", count(Lane::Ready)), GREEN));
    }
    let header = bar(row![
        text(&project.name).size(17).font(bold()),
        stats,
        space::horizontal(),
        icon_button(Icon::Refresh, Message::PollGithub),
        icon_button(Icon::Settings, Message::OpenSettings),
    ]
    .spacing(14)
    .align_y(Center));

    let body = iced::widget::responsive(move |size| {
        let width = (size.width - 2.0 * PAD).max(MIN_BOARD);
        let shown = shown_repos(app, project);
        let boards_count = shown.len().max(1) as f32;
        let board_width = ((width - (boards_count - 1.0) * GAP) / boards_count).max(MIN_BOARD);
        let boards = Row::with_children(
            shown
                .iter()
                .map(|&repo| board(app, project, repo, board_width, shown.len() > 1)),
        )
        .spacing(GAP);
        let mut content = column![map_canvas(app, project, &shown, width, board_width)].spacing(14);
        if project.repos.len() > 1 {
            content = content.push(switcher(app, project, width));
        }
        scrollable(content.push(boards).padding(PAD))
            .direction(scrollable::Direction::Both {
                vertical: scrollable::Scrollbar::new(),
                horizontal: scrollable::Scrollbar::new(),
            })
            .width(Fill)
            .height(Fill)
            .into()
    });
    column![header, hline(), body]
        .width(Fill)
        .height(Fill)
        .into()
}

fn map_canvas<'a>(
    app: &'a App,
    project: &'a Project,
    shown: &[usize],
    width: f32,
    board_width: f32,
) -> El<'a> {
    let mood = |agent: &Agent| {
        if agent.needs_user {
            Mood::NeedsUser
        } else if agent.busy {
            Mood::Busy
        } else {
            Mood::Idle
        }
    };
    let state_word = |agent: &Agent| match mood(agent) {
        Mood::NeedsUser => "needs you",
        Mood::Busy => "working",
        Mood::Idle => "idle",
    };
    let repo_count = project.repos.len().max(1) as f32;
    let (lane_width, _) = lane_size(board_width);
    let mut leads = Vec::new();
    let mut flows = Vec::new();
    for (index, repo) in project.repos.iter().enumerate() {
        let Some(agent) = project.lead_of(index) else {
            continue;
        };
        let x = width * (index as f32 + 0.5) / repo_count;
        // New workers drop onto the Building lane of this repo's board.
        let drop_x = match shown.iter().position(|&repo| repo == index) {
            Some(place) => place as f32 * (board_width + GAP) + lane_width / 2.0,
            None => x,
        };
        let workers = project.cards.iter().filter(|c| c.repo == index).count();
        leads.push(Node {
            id: agent.id,
            x,
            title: repo.name.clone(),
            subtitle: format!("{workers} tasks  ·  {}", state_word(agent)),
            mood: mood(agent),
            selected: app.selected == Some(agent.id),
            dim: !shown.contains(&index),
            drop_x,
        });
        flows.push(Flow {
            pulse: app.pulse(agent.id),
            stream: agent.busy,
            births: app.births(agent.id),
        });
    }
    let chief = project.chief().map(|agent| Node {
        id: agent.id,
        x: width / 2.0,
        title: "Orchestrator".to_owned(),
        subtitle: format!("{}  ·  {}", agent.spec.label(), state_word(agent)),
        mood: mood(agent),
        selected: app.selected == Some(agent.id),
        dim: false,
        drop_x: width / 2.0,
    });
    canvas(MapView {
        chief,
        leads,
        flows,
        phase: app.phase,
    })
    .width(Length::Fixed(width))
    .height(Length::Fixed(map::HEIGHT))
    .into()
}

/// "All repos" or one repo: which boards are on screen.
fn switcher<'a>(app: &'a App, project: &'a Project, width: f32) -> El<'a> {
    let chip = |which: Icon, label: &'a str, active: bool, message: Message| {
        let tint = if active { VIOLET } else { MUTED };
        button(labeled(which, label, tint))
            .padding([6, 12])
            .style(ghost(active))
            .on_press(message)
    };
    let all_label = if project.repos.len() > MAX_BOARDS {
        "First 3 repos"
    } else {
        "All repos"
    };
    let mut chips = row![chip(
        Icon::Grid,
        all_label,
        app.focus.is_none(),
        Message::Focus(None)
    )]
    .spacing(4);
    for (index, repo) in project.repos.iter().enumerate() {
        chips = chips.push(chip(
            Icon::Folder,
            &repo.name,
            app.focus == Some(index),
            Message::Focus(Some(index)),
        ));
    }
    let tray = container(chips).padding(4).style(panel(PANEL, LINE, 12.0));
    container(tray).center_x(width).into()
}

/// One repo's board: four lanes in one frame with thin lines between them.
fn board<'a>(
    app: &'a App,
    project: &'a Project,
    repo: usize,
    board_width: f32,
    titled: bool,
) -> El<'a> {
    let (lane_width, wide) = lane_size(board_width);
    let lane_view = |lane: Lane| -> El<'a> {
        let cards: Vec<&Card> = project
            .cards
            .iter()
            .filter(|c| c.repo == repo && c.column == lane && app.reveal(c.id) > 0.0)
            .collect();
        let tint = column_color(lane);
        let head = container(
            row![
                dot(tint),
                text(lane.title()).size(13).font(bold()),
                space::horizontal(),
                text(cards.len().to_string()).size(12).color(MUTED),
            ]
            .spacing(10)
            .align_y(Center),
        )
        .height(44)
        .padding([0, 16])
        .align_y(Center);
        let mut list = Column::new().spacing(10).padding(12);
        if cards.is_empty() {
            list = list.push(
                container(text(lane.hint()).size(12).color(MUTED.scale_alpha(0.5))).padding([6, 4]),
            );
        }
        for item in cards {
            list = list.push(card_view(app, project, item));
        }
        column![head, hline(), list].width(lane_width).into()
    };
    // An invisible post that keeps short boards from looking squashed.
    let post = |height: f32| Space::new().width(0).height(height);
    // The lines between lanes stretch to the tallest lane, so every row and
    // frame here must take its height from its content.
    let lanes: El<'a> = if wide {
        row![
            lane_view(Lane::Working),
            vline(),
            lane_view(Lane::InReview),
            vline(),
            lane_view(Lane::NeedsYou),
            vline(),
            lane_view(Lane::Ready),
            post(440.0),
        ]
        .height(Length::Shrink)
        .into()
    } else {
        column![
            row![
                lane_view(Lane::Working),
                vline(),
                lane_view(Lane::InReview),
                post(240.0)
            ]
            .height(Length::Shrink),
            hline(),
            row![
                lane_view(Lane::NeedsYou),
                vline(),
                lane_view(Lane::Ready),
                post(240.0)
            ]
            .height(Length::Shrink),
        ]
        .height(Length::Shrink)
        .into()
    };
    let frame = container(lanes)
        .width(board_width)
        .height(Length::Shrink)
        .padding(1)
        .clip(true)
        .style(panel(LANE, LINE, 14.0));
    let mut content = Column::new()
        .spacing(10)
        .width(board_width)
        .height(Length::Shrink);
    if titled && let Some(info) = project.repos.get(repo) {
        let total = project.cards.iter().filter(|c| c.repo == repo).count();
        content = content.push(
            row![
                icon(Icon::Folder, 14.0, MUTED),
                text(&info.name).size(13).font(bold()),
                text(format!("{total} tasks")).size(12).color(MUTED),
            ]
            .spacing(8)
            .align_y(Center),
        );
    }
    content.push(frame).into()
}

/// One line with an icon, used on cards and in the popup.
fn fact<'a>(which: Icon, label: String, color: Color) -> El<'a> {
    row![icon(which, 13.0, color), text(label).size(12).color(color)]
        .spacing(6)
        .align_y(Center)
        .into()
}

fn spinner<'a>(app: &App, color: Color) -> El<'a> {
    canvas(Spinner {
        phase: app.phase,
        color,
    })
    .width(14)
    .height(14)
    .into()
}

/// The colour of the tool an agent runs on.
fn tool_color(agent: Option<&Agent>) -> Color {
    match agent.map(|a| &a.spec.provider) {
        Some(Provider::Claude) => CLAUDE,
        Some(Provider::Codex) => TEXT,
        Some(Provider::Gemini) => BLUE,
        None => MUTED,
    }
}

fn card_view<'a>(app: &'a App, project: &'a Project, item: &'a Card) -> El<'a> {
    let accent = column_color(item.column);
    let working = item.column == Lane::Working;
    let tool = tool_color(project.agent(item.worker));
    let avatar = container(icon(Icon::Cpu, 15.0, tool))
        .center_x(28)
        .center_y(28)
        .style(panel(tool.scale_alpha(0.12), tool.scale_alpha(0.32), 8.0));
    let mut top = column![
        row![avatar, text(&item.title).size(14).font(bold()).width(Fill)].spacing(10),
        fact(Icon::Branch, item.branch.clone(), MUTED),
    ]
    .spacing(9);
    let mut numbers = Row::new().spacing(8).align_y(Center);
    if let Some(pr) = &item.pr {
        numbers = numbers
            .push(icon(Icon::PullRequest, 15.0, accent))
            .push(text(format!("#{}", pr.number)).size(14).font(bold()));
    }
    numbers = numbers.push(space::horizontal());
    if let Some(issue) = item.issue {
        numbers = numbers.push(fact(Icon::Alert, format!("#{issue}"), MUTED));
    }
    if item.pr.is_some() || item.issue.is_some() {
        top = top.push(numbers);
    }

    let mut foot = Row::new().spacing(8).align_y(Center);
    if working {
        foot = foot.push(spinner(app, accent));
    }
    foot = foot.push(
        container(
            text(&item.label)
                .size(12)
                .color(accent)
                .wrapping(text::Wrapping::None),
        )
        .width(Fill)
        .clip(true),
    );
    if item.column == Lane::Ready && item.pr.is_some() {
        foot = foot.push(
            button(labeled(Icon::Merge, "Merge", Color::BLACK))
                .padding([5, 10])
                .style(solid(GREEN))
                .on_press(Message::Merge(item.id)),
        );
    } else {
        foot = foot.push(text(ago(item.updated)).size(12).color(MUTED));
    }
    let divider = if item.column == Lane::NeedsYou {
        mix(LINE, RED, 0.35)
    } else {
        LINE
    };
    let body = column![
        container(top).padding(12),
        rule::horizontal(1).style(move |theme| rule::Style {
            color: divider,
            ..line(theme)
        }),
        container(foot).padding([8, 12]).height(42).align_y(Center),
    ];

    // A working card breathes; a card that just arrived or moved is lit.
    let pulse = if working {
        (app.clock() * 2.2 + item.id as f32).sin() * 0.5 + 0.5
    } else {
        0.0
    };
    let reveal = app.reveal(item.id);
    let glow = app.glow(item.id) * reveal;
    let face = button(body)
        .width(Fill)
        .padding(0)
        .style(card(
            item.column,
            app.selected == Some(item.worker),
            glow,
            pulse,
        ))
        .on_press(Message::OpenCard(item.id));
    // A new card slides up into its place.
    container(face)
        .padding(Padding {
            top: (1.0 - reveal) * 18.0,
            ..Padding::ZERO
        })
        .into()
}

// ----------------------------------------------------------- card popup

/// The details of one card, on top of everything. `progress` goes from 0 to
/// 1 while it slides in.
fn card_popup<'a>(
    project: &'a Project,
    item: &'a Card,
    progress: f32,
    github: Option<&str>,
) -> El<'a> {
    let accent = column_color(item.column);
    let worker = project.agent(item.worker);
    let repo = project
        .repos
        .get(item.repo)
        .map(|r| r.name.clone())
        .unwrap_or_default();

    let head = row![
        column![
            row![
                pill(item.column.title().to_owned(), accent),
                text(&item.label).size(12).color(accent)
            ]
            .spacing(10)
            .align_y(Center),
            text(&item.title).size(20).font(bold()),
        ]
        .spacing(10)
        .width(Fill),
        icon_button(Icon::Close, Message::ClosePopup),
    ]
    .spacing(12);

    let mut facts = column![
        fact(Icon::Folder, format!("Repo  {repo}"), MUTED),
        fact(Icon::Branch, format!("Branch  {}", item.branch), MUTED),
    ]
    .spacing(9);
    if let Some(issue) = item.issue {
        facts = facts.push(fact(Icon::Alert, format!("Issue  #{issue}"), MUTED));
    }
    match &item.pr {
        Some(pr) => {
            let review = match pr.review.as_str() {
                "APPROVED" => "approved",
                "CHANGES_REQUESTED" => "changes requested",
                "REVIEW_REQUIRED" => "waiting for review",
                _ => "no review needed",
            };
            facts = facts
                .push(fact(
                    Icon::PullRequest,
                    format!("Pull request  #{}  ·  {review}", pr.number),
                    TEXT,
                ))
                .push(fact(
                    Icon::CheckCircle,
                    format!(
                        "Checks  {} of {} passed{}",
                        pr.checks_passed,
                        pr.checks_total,
                        if pr.checks_failed > 0 {
                            format!("  ·  {} failed", pr.checks_failed)
                        } else {
                            String::new()
                        }
                    ),
                    if pr.checks_failed > 0 { RED } else { MUTED },
                ));
        }
        None => facts = facts.push(fact(Icon::PullRequest, "No pull request yet".into(), MUTED)),
    }
    if let Some(agent) = worker {
        facts = facts.push(fact(
            Icon::Cpu,
            format!("Worker  {}  ·  {}", agent.name, agent.spec.label()),
            MUTED,
        ));
    }
    facts = facts.push(fact(
        Icon::Clock,
        format!("In this column since  {}", ago(item.updated)),
        MUTED,
    ));

    let mut activity = column![text("LATEST ACTIVITY").size(11).color(MUTED)].spacing(8);
    let entries = worker.map(|a| a.transcript.as_slice()).unwrap_or_default();
    if entries.is_empty() {
        activity = activity.push(text("Nothing yet.").size(12).color(MUTED));
    }
    for entry in entries.iter().rev().take(3).rev() {
        activity = activity.push(entry_view(entry, 280));
    }

    // Links to GitHub, when the repo's address there is known.
    let mut links = Row::new().spacing(8);
    if let Some(name) = github {
        if let Some(pr) = &item.pr {
            links = links.push(
                button(labeled(Icon::PullRequest, "Open pull request", MUTED))
                    .padding([7, 12])
                    .style(ghost(true))
                    .on_press(Message::Open(format!(
                        "https://github.com/{name}/pull/{}",
                        pr.number
                    ))),
            );
        }
        if let Some(issue) = item.issue {
            links = links.push(
                button(labeled(Icon::Alert, "Open issue", MUTED))
                    .padding([7, 12])
                    .style(ghost(true))
                    .on_press(Message::Open(format!(
                        "https://github.com/{name}/issues/{issue}"
                    ))),
            );
        }
        facts = facts.push(links);
    }

    let mut actions = row![
        button(labeled(Icon::Chat, "Chat with this worker", Color::BLACK))
            .padding([9, 14])
            .style(solid(VIOLET))
            .on_press(Message::ChatWith(item.worker)),
    ]
    .spacing(10)
    .align_y(Center);
    if item.column == Lane::Ready && item.pr.is_some() {
        actions = actions.push(
            button(labeled(Icon::Merge, "Merge", Color::BLACK))
                .padding([9, 14])
                .style(solid(GREEN))
                .on_press(Message::Merge(item.id)),
        );
    }
    actions = actions.push(space::horizontal()).push(
        button(labeled(Icon::Trash, "Remove card", MUTED))
            .padding([9, 12])
            .style(ghost(false))
            .on_press(Message::DismissCard(item.id)),
    );

    let sheet = container(
        column![
            head,
            hline(),
            facts,
            hline(),
            scrollable(activity).height(Length::Shrink),
            hline(),
            actions
        ]
        .spacing(16),
    )
    .width(520.0 + 20.0 * progress)
    .max_height(640)
    .padding(24)
    .style(panel(PANEL, mix(LINE, accent, 0.35), 18.0));

    // The sheet starts a little lower and rises into place while the
    // background darkens.
    let rise = Padding {
        top: (1.0 - progress) * 56.0,
        ..Padding::ZERO
    };
    let shade = Color::from_rgba(0.0, 0.0, 0.0, 0.62 * progress);
    opaque(
        mouse_area(center(container(opaque(sheet)).padding(rise)).style(panel(shade, shade, 0.0)))
            .on_press(Message::ClosePopup),
    )
}

// ------------------------------------------------------------------ chat

/// Three dots that light up one after the other.
fn typing<'a>(app: &App, color: Color) -> El<'a> {
    Row::with_children((0..3).map(|step| {
        let wave = ((app.clock() * 5.0 - step as f32 * 0.9).sin() * 0.5 + 0.5).powi(2);
        let tint = color.scale_alpha(0.25 + 0.75 * wave);
        container(Space::new().width(6).height(6))
            .style(panel(tint, tint, 3.0))
            .into()
    }))
    .spacing(4)
    .align_y(Center)
    .into()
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
                .size(12)
                .font(iced::Font::MONOSPACE)
                .color(mix(VIOLET, TEXT, 0.6)),
        )
        .width(Fill)
        .padding(10)
        .style(panel(BG, LINE, 8.0))
        .into()
    };
    let mut block = Column::new().spacing(6);
    let mut code: Option<Vec<String>> = None;
    for line in source.lines() {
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
        if trimmed.is_empty() {
            block = block.push(Space::new().height(2));
        } else if trimmed.starts_with('#') {
            let title = trimmed.trim_start_matches('#').trim().replace("**", "");
            block = block.push(text(title).size(14).font(bold()));
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            block = block
                .push(row![text("•").size(13).color(VIOLET), inline(rest, 13.0, TEXT)].spacing(8));
        } else {
            block = block.push(inline(trimmed, 13.0, TEXT));
        }
    }
    if let Some(lines) = code {
        block = block.push(code_box(lines));
    }
    block.into()
}

/// The icon for one step an agent took.
fn step_icon(line: &str) -> Icon {
    match line.split(' ').next().unwrap_or_default() {
        "Editing" | "Writing" => Icon::Code,
        "Reading" | "Searching" => Icon::Eye,
        "Running" => Icon::Cpu,
        _ => Icon::Settings,
    }
}

/// The steps an agent took in a row, as one compact list.
fn steps<'a>(app: &App, entries: &'a [Entry], running: bool) -> El<'a> {
    const SHOWN: usize = 5;
    let hidden = entries.len().saturating_sub(SHOWN);
    let mut list = Column::new().spacing(7);
    if hidden > 0 {
        list = list.push(
            text(format!("{hidden} earlier steps"))
                .size(11)
                .color(MUTED.scale_alpha(0.7)),
        );
    }
    let last = entries.len() - hidden - 1;
    for (index, entry) in entries[hidden..].iter().enumerate() {
        let active = running && index == last;
        let lead: El<'a> = if active {
            spinner(app, BLUE)
        } else {
            icon(step_icon(&entry.text), 13.0, MUTED)
        };
        list = list.push(
            row![
                lead,
                text(&entry.text)
                    .size(12)
                    .font(iced::Font::MONOSPACE)
                    .color(if active { TEXT } else { MUTED })
            ]
            .spacing(9)
            .align_y(Center),
        );
    }
    container(list)
        .width(Fill)
        .padding([10, 12])
        .style(panel(BG, LINE, 10.0))
        .into()
}

/// A small name line above a message.
fn byline<'a>(which: Icon, name: String, color: Color) -> El<'a> {
    row![
        icon(which, 13.0, color),
        text(name).size(11).font(bold()).color(color)
    ]
    .spacing(6)
    .align_y(Center)
    .into()
}

/// One message in the chat.
fn message_view<'a>(entry: &'a Entry, speaker: &str) -> El<'a> {
    match &entry.who {
        Who::User => row![
            space::horizontal(),
            container(
                text(&entry.text)
                    .size(13)
                    .color(TEXT)
                    .shaping(text::Shaping::Advanced)
            )
            .max_width(290)
            .padding([9, 13])
            .style(panel(
                mix(CARD, VIOLET, 0.30),
                VIOLET.scale_alpha(0.5),
                14.0
            )),
        ]
        .into(),
        Who::Agent => column![
            byline(Icon::Cpu, speaker.to_owned(), GREEN),
            rich(&entry.text)
        ]
        .spacing(6)
        .into(),
        Who::From(from) => container(
            column![
                byline(Icon::Chat, format!("{from} reports"), BLUE),
                rich(&entry.text)
            ]
            .spacing(6),
        )
        .width(Fill)
        .padding(12)
        .style(panel(mix(LANE, BLUE, 0.06), BLUE.scale_alpha(0.28), 12.0))
        .into(),
        Who::System => container(
            row![
                icon(Icon::Alert, 13.0, ORANGE),
                inline(&entry.text, 12.0, MUTED)
            ]
            .spacing(8),
        )
        .width(Fill)
        .padding([8, 12])
        .style(panel(
            mix(LANE, ORANGE, 0.05),
            ORANGE.scale_alpha(0.22),
            10.0,
        ))
        .into(),
        Who::Tool => fact(step_icon(&entry.text), entry.text.clone(), MUTED),
    }
}

fn chat<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let chief_id = project.chief().map(|a| a.id);
    let Some(agent) = app.selected.and_then(|id| project.agent(id)) else {
        return container(
            text("Click the orchestrator, a team lead or a card to chat with it.")
                .size(13)
                .color(MUTED),
        )
        .width(CHAT)
        .height(Fill)
        .padding(PAD)
        .style(panel(PANEL, PANEL, 0.0))
        .into();
    };
    let is_chief = agent.role == Role::Chief;
    let (title, speaker, hint) = match &agent.role {
        Role::Chief => (
            "Orchestrator".to_owned(),
            "Orchestrator".to_owned(),
            "Tell the orchestrator what to build…",
        ),
        Role::Lead { repo } => {
            let name = project
                .repos
                .get(*repo)
                .map(|r| r.name.as_str())
                .unwrap_or_default();
            (
                format!("Team lead · {name}"),
                format!("Lead of {name}"),
                "Message this team lead…",
            )
        }
        Role::Worker { card, .. } => (
            project
                .cards
                .iter()
                .find(|c| c.id == *card)
                .map(|c| c.title.clone())
                .unwrap_or_else(|| "Worker".to_owned()),
            "Worker".to_owned(),
            "Message this worker…",
        ),
    };
    let tool = tool_color(Some(agent));
    let mut head = Row::new().spacing(10).align_y(Center);
    if !is_chief && let Some(chief) = chief_id {
        head = head.push(icon_button(Icon::Back, Message::SelectAgent(chief)));
    }
    head = head.push(
        container(icon(Icon::Cpu, 17.0, tool))
            .center_x(34)
            .center_y(34)
            .style(panel(tool.scale_alpha(0.12), tool.scale_alpha(0.32), 10.0)),
    );
    let state: El<'a> = if agent.busy {
        row![typing(app, BLUE), text("working").size(12).color(BLUE)]
            .spacing(7)
            .align_y(Center)
            .into()
    } else if agent.needs_user {
        row![
            icon(Icon::User, 13.0, ORANGE),
            text("waiting for you").size(12).color(ORANGE)
        ]
        .spacing(7)
        .align_y(Center)
        .into()
    } else {
        row![dot(GREEN), text("ready").size(12).color(MUTED)]
            .spacing(7)
            .align_y(Center)
            .into()
    };
    head = head.push(
        column![
            text(title).size(15).font(bold()),
            row![
                text(agent.spec.label()).size(12).color(MUTED),
                text("·").size(12).color(MUTED),
                state
            ]
            .spacing(7)
            .align_y(Center),
        ]
        .spacing(3)
        .width(Fill),
    );
    if agent.busy {
        head = head.push(
            button(labeled(Icon::Stop, "Stop", Color::BLACK))
                .padding([6, 10])
                .style(solid(RED))
                .on_press(Message::Stop(agent.id)),
        );
    }

    let skip = agent.transcript.len().saturating_sub(120);
    let entries = &agent.transcript[skip..];
    // What the agent is writing right now, without its action block.
    let live = agent
        .live
        .split("```sugento")
        .next()
        .unwrap_or_default()
        .trim();
    let mut log = Column::new().spacing(14).padding(PAD);
    if entries.is_empty() {
        let help = if is_chief {
            "This is your one chat. Say what you want in plain words. The orchestrator writes a plan, the team leads turn it into GitHub issues, and workers open the pull requests."
        } else {
            "No messages yet. Write below to talk to this agent directly."
        };
        log = log.push(
            column![
                icon(Icon::Chat, 22.0, VIOLET),
                text(help).size(13).color(MUTED)
            ]
            .spacing(12),
        );
    }
    let mut index = 0;
    while index < entries.len() {
        if entries[index].who == Who::Tool {
            let from = index;
            while index < entries.len() && entries[index].who == Who::Tool {
                index += 1;
            }
            let running = agent.busy && index == entries.len() && live.is_empty();
            log = log.push(steps(app, &entries[from..index], running));
        } else {
            log = log.push(message_view(&entries[index], &speaker));
            index += 1;
        }
    }
    if agent.busy {
        if !live.is_empty() {
            log =
                log.push(column![byline(Icon::Cpu, speaker.clone(), GREEN), rich(live)].spacing(6));
        }
        let doing = if !live.is_empty() {
            "Writing".to_owned()
        } else if agent.activity.is_empty() {
            "Thinking".to_owned()
        } else {
            agent.activity.clone()
        };
        log = log.push(
            row![typing(app, BLUE), text(doing).size(12).color(BLUE)]
                .spacing(9)
                .align_y(Center),
        );
    } else if !agent.inbox.is_empty() {
        log = log.push(
            row![
                icon(Icon::Clock, 13.0, MUTED),
                text("Queued, waiting for a free slot")
                    .size(12)
                    .color(MUTED)
            ]
            .spacing(8)
            .align_y(Center),
        );
    }

    // One-click starters, so an empty box is never a dead end.
    let starters: &[&str] = if is_chief {
        &["What needs me?", "Status report", "Plan a feature: "]
    } else {
        &["What are you doing?", "What is blocking you?"]
    };
    let chips = Row::with_children(starters.iter().map(|&label| {
        button(text(label.trim_end_matches(": ")).size(12))
            .padding([5, 10])
            .style(ghost(true))
            .on_press(Message::Input(label.to_owned()))
            .into()
    }))
    .spacing(6);
    let composer = row![
        text_input(hint, &app.input)
            .on_input(Message::Input)
            .on_submit(Message::Send)
            .padding(11)
            .size(14)
            .style(input),
        button(center(icon(Icon::Send, 17.0, Color::BLACK)))
            .width(42)
            .height(42)
            .padding(0)
            .style(solid(VIOLET))
            .on_press(Message::Send),
    ]
    .spacing(8)
    .align_y(Center);
    let foot = column![
        chips,
        composer,
        text("Enter sends. Click a lead or a card to talk to that agent instead.")
            .size(11)
            .color(MUTED.scale_alpha(0.7)),
    ]
    .spacing(10);

    let content = column![
        bar(head),
        hline(),
        scrollable(log).height(Fill).width(Fill).anchor_bottom(),
        hline(),
        container(foot).padding(14),
    ];
    container(content)
        .width(CHAT)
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
        Who::From(from) => (format!("from {from}"), BLUE, LANE),
        Who::System => ("App".to_owned(), ORANGE, LANE),
        Who::Tool => return fact(step_icon(&entry.text), entry.text.clone(), MUTED),
    };
    let shown: String = if entry.text.chars().count() > limit {
        let cut: String = entry.text.chars().take(limit).collect();
        format!("{cut}…")
    } else {
        entry.text.clone()
    };
    let body = column![
        text(name).size(11).font(bold()).color(color),
        text(shown)
            .size(13)
            .color(TEXT)
            .shaping(text::Shaping::Advanced),
    ]
    .spacing(4);
    container(body)
        .width(Fill)
        .padding(11)
        .style(panel(fill, LINE, 12.0))
        .into()
}

// ------------------------------------------------------ forms + settings

fn field<'a>(label: &'a str, help: &'a str, control: El<'a>) -> El<'a> {
    let mut block = column![text(label).size(13).font(bold())].spacing(6);
    if !help.is_empty() {
        block = block.push(text(help).size(12).color(MUTED));
    }
    block.push(control).into()
}

fn text_field<'a>(
    hint: &'a str,
    value: &'a str,
    on_input: impl Fn(String) -> Message + 'a,
) -> El<'a> {
    text_input(hint, value)
        .on_input(on_input)
        .padding(10)
        .size(14)
        .style(input)
        .into()
}

/// A number with minus and plus buttons.
fn stepper<'a>(value: String, step: fn(i32) -> Message) -> El<'a> {
    row![
        icon_button(Icon::Minus, step(-1)),
        container(text(value).size(14).font(bold())).center_x(64),
        icon_button(Icon::Plus, step(1)),
    ]
    .spacing(6)
    .align_y(Center)
    .into()
}

/// A settings row: words on the left, the control on the right.
fn setting<'a>(label: &'a str, help: &'a str, control: El<'a>) -> El<'a> {
    container(
        row![
            column![
                text(label).size(14).font(bold()),
                text(help).size(12).color(MUTED)
            ]
            .spacing(4)
            .width(Fill),
            control,
        ]
        .spacing(20)
        .align_y(Center),
    )
    .padding(16)
    .style(panel(PANEL, LINE, 14.0))
    .into()
}

fn switch<'a>(on: bool, message: Message) -> El<'a> {
    let (label, tint) = if on { ("On", ORANGE) } else { ("Off", MUTED) };
    button(text(label).size(13).font(bold()))
        .padding([7, 16])
        .style(solid(tint))
        .on_press(message)
        .into()
}

fn section<'a>(title: &'a str) -> El<'a> {
    text(title).size(11).color(MUTED).into()
}

fn settings_view<'a>(app: &'a App, settings: &'a Settings, project: &'a Project) -> El<'a> {
    let header = bar(row![
        icon_button(Icon::Back, Message::CloseSettings),
        text("Settings").size(17).font(bold()),
        text(&project.name).size(13).color(MUTED),
    ]
    .spacing(12)
    .align_y(Center));

    let mut repos = Column::new().spacing(8);
    for repo in &project.repos {
        repos = repos.push(
            row![
                icon(Icon::Folder, 14.0, MUTED),
                text(&repo.name).size(13).font(bold()),
                text(repo.path.display().to_string()).size(12).color(MUTED),
            ]
            .spacing(10)
            .align_y(Center),
        );
    }
    repos = repos.push(
        button(labeled(Icon::Plus, "Add a repo", MUTED))
            .padding([7, 12])
            .style(ghost(true))
            .on_press(Message::AddRepo),
    );

    let mut save_row = row![
        button(text("Save").size(13).font(bold()))
            .padding([8, 18])
            .style(solid(VIOLET))
            .on_press(Message::SaveSettings)
    ]
    .spacing(12)
    .align_y(Center);
    if settings.saved {
        save_row = save_row.push(fact(Icon::CheckCircle, "Saved".into(), GREEN));
    }
    if let Some(error) = &settings.error {
        save_row = save_row.push(text(error).size(12).color(RED));
    }

    let delete_label = if settings.confirm_delete {
        "Click again to remove"
    } else {
        "Remove project"
    };
    let content = column![
        section("PROJECT"),
        field(
            "Name",
            "",
            text_field("My product", &settings.name, Message::SetName)
        ),
        field(
            "Repos",
            "Each repo has its own team lead and board.",
            repos.into()
        ),
        section("MODELS"),
        field(
            "Orchestrator and team leads",
            "Your best model: it plans and manages. Written as tool:model, such as claude:fable or codex.",
            text_field("claude:fable", &settings.chief, Message::SetChief),
        ),
        field(
            "Workers",
            "Models for the tasks, separated by commas. They can come from other tools: codex, gemini:flash, claude:haiku. Leads pick one per task; the first is the default.",
            text_field("claude:haiku, claude:sonnet", &settings.workers, Message::SetWorkers),
        ),
        save_row,
        section("BEHAVIOUR"),
        setting(
            "Agents at the same time",
            "A lower number is gentler on your usage limits.",
            stepper(project.max_running.to_string(), Message::Parallel),
        ),
        setting(
            "Self-fix tries",
            "How often a worker fixes failing checks or review comments by itself before the card becomes your call.",
            stepper(project.max_fix.to_string(), Message::FixTries),
        ),
        setting(
            "Full access",
            "Off: agents may read and edit files and run git and gh. On: they may run any command, which they need to run your tests.",
            switch(project.full_access, Message::ToggleAccess),
        ),
        section("APP"),
        setting(
            "Zoom",
            "Makes everything smaller or bigger, to fit more boards on screen.",
            stepper(
                format!("{}%", (app.state.scale * 100.0).round()),
                Message::Zoom
            ),
        ),
        section("DANGER"),
        setting(
            "Remove this project",
            "Removes it from Sugento only. Your repos, branches and pull requests are not touched.",
            button(labeled(Icon::Trash, delete_label, Color::BLACK))
                .padding([8, 14])
                .style(solid(RED))
                .on_press(Message::DeleteProject)
                .into(),
        ),
    ]
    .spacing(16)
    .max_width(720);

    column![
        header,
        hline(),
        scrollable(container(content).padding(28).width(Fill))
            .width(Fill)
            .height(Fill)
    ]
    .width(Fill)
    .height(Fill)
    .into()
}

/// The four numbered steps at the top of the setup.
fn wizard_steps<'a>(current: usize) -> El<'a> {
    const NAMES: [&str; 4] = ["Tools", "Repos", "Team", "First task"];
    let mut bar = Row::new().spacing(10).align_y(Center);
    for (index, name) in NAMES.iter().enumerate() {
        let (fill, ink, label) = if index < current {
            (GREEN, Color::BLACK, MUTED)
        } else if index == current {
            (VIOLET, Color::BLACK, TEXT)
        } else {
            (CARD, MUTED, MUTED)
        };
        let badge = container(
            text((index + 1).to_string())
                .size(12)
                .font(bold())
                .color(ink),
        )
        .center_x(24)
        .center_y(24)
        .style(panel(fill, fill, 12.0));
        bar = bar.push(
            button(
                row![badge, text(*name).size(13).color(label)]
                    .spacing(8)
                    .align_y(Center),
            )
            .padding(4)
            .style(ghost(false))
            .on_press_maybe((index < current).then_some(Message::FormStep(index))),
        );
        if index + 1 < NAMES.len() {
            let tint = if index < current { GREEN } else { LINE };
            bar =
                bar.push(container(Space::new().width(40).height(2)).style(panel(tint, tint, 1.0)));
        }
    }
    bar.into()
}

/// One tool on the first setup step: is it there, and if not, what to do.
fn tool_row<'a>(app: &App, tool: &'a Tool) -> El<'a> {
    let (mark, note, tint): (El<'a>, String, Color) = match &tool.state {
        ToolState::Checking => (spinner(app, MUTED), "Checking…".to_owned(), MUTED),
        ToolState::Ready(version) => (icon(Icon::CheckCircle, 17.0, GREEN), version.clone(), MUTED),
        ToolState::SignedOut => (
            icon(Icon::Alert, 17.0, ORANGE),
            format!("Not signed in. {}", tool.sign_in),
            ORANGE,
        ),
        ToolState::Missing => {
            let tint = if tool.required { RED } else { MUTED };
            (
                icon(Icon::Alert, 17.0, tint),
                format!("Not found. {}", tool.install),
                tint,
            )
        }
    };
    let need = if tool.required { "needed" } else { "optional" };
    container(
        row![
            mark,
            column![
                row![
                    text(tool.name).size(14).font(bold()),
                    text(need).size(11).color(MUTED.scale_alpha(0.7))
                ]
                .spacing(8)
                .align_y(Center),
                text(tool.why).size(12).color(MUTED)
            ]
            .spacing(3)
            .width(Fill),
            container(text(note).size(12).font(iced::Font::MONOSPACE).color(tint)).max_width(330),
        ]
        .spacing(14)
        .align_y(Center),
    )
    .padding(14)
    .style(panel(PANEL, LINE, 12.0))
    .into()
}

/// A pickable model. Greyed out when its tool is not ready.
fn model_chip<'a>(
    app: &App,
    label: &'a str,
    spec: &'a str,
    picked: bool,
    message: Message,
) -> El<'a> {
    let key = spec.split(':').next().unwrap_or_default();
    let usable = app.tools.iter().any(|t| t.key == key && t.state.ready());
    let tint = match key {
        "claude" => CLAUDE,
        "gemini" => BLUE,
        _ => TEXT,
    };
    let mut face = row![dot(if usable { tint } else { MUTED.scale_alpha(0.4) })]
        .spacing(8)
        .align_y(Center);
    face = face.push(
        text(label)
            .size(13)
            .color(if usable { TEXT } else { MUTED }),
    );
    if picked {
        face = face.push(icon(Icon::CheckCircle, 14.0, VIOLET));
    } else if !usable {
        face = face.push(text("not installed").size(11).color(MUTED.scale_alpha(0.6)));
    }
    button(face)
        .padding([8, 12])
        .style(ghost(picked))
        .on_press_maybe((usable || picked).then_some(message))
        .into()
}

/// The guided setup of a new project, one small step at a time.
fn form_view<'a>(app: &'a App, form: &'a Form) -> El<'a> {
    let title = |head: &'a str, sub: &'a str| -> El<'a> {
        column![
            text(head).size(24).font(bold()),
            text(sub).size(13).color(MUTED)
        ]
        .spacing(8)
        .into()
    };
    let mut content = column![wizard_steps(form.step)].spacing(22).max_width(720);
    let mut next_label = "Next";

    match form.step {
        0 => {
            content = content.push(title(
                "Check your tools",
                "Sugento drives tools you already have, on the subscriptions you already pay for. You need Git, the GitHub CLI, and at least one agent tool.",
            ));
            let mut list = Column::new().spacing(8);
            for tool in &app.tools {
                list = list.push(tool_row(app, tool));
            }
            content = content.push(list);
            let checking = app.tools.iter().any(|t| t.state == ToolState::Checking);
            let verdict: El<'a> = if checking {
                text("Checking…").size(13).color(MUTED).into()
            } else if setup::ready(&app.tools) {
                fact(Icon::CheckCircle, "You are ready to go.".to_owned(), GREEN)
            } else {
                fact(
                    Icon::Alert,
                    "Fix the marked items in a terminal, then check again.".to_owned(),
                    ORANGE,
                )
            };
            content = content.push(
                row![
                    verdict,
                    space::horizontal(),
                    button(labeled(Icon::Refresh, "Check again", MUTED))
                        .padding([7, 12])
                        .style(ghost(true))
                        .on_press(Message::CheckTools)
                ]
                .align_y(Center),
            );
            if !checking && !setup::ready(&app.tools) {
                next_label = "Continue anyway";
            }
        }
        1 => {
            content = content.push(title(
                "Pick your repos",
                "Choose the folders of the repos this project covers. Each one gets its own team lead and board.",
            ));
            let mut repos = Column::new().spacing(12);
            for (index, path) in form.repos.iter().enumerate() {
                let verdict: El<'a> = match form.checks.get(index) {
                    Some(RepoCheck::Good(name)) => {
                        fact(Icon::CheckCircle, format!("GitHub repo {name}"), GREEN)
                    }
                    Some(RepoCheck::NoGithub) => fact(
                        Icon::Alert,
                        "A git repo, but no GitHub address was found. Issues and pull requests need one.".to_owned(),
                        ORANGE,
                    ),
                    Some(RepoCheck::NotGit) => fact(
                        Icon::Alert,
                        "This folder is not a git repo.".to_owned(),
                        RED,
                    ),
                    Some(RepoCheck::Missing) => {
                        fact(Icon::Alert, "There is no such folder.".to_owned(), RED)
                    }
                    _ => Space::new().height(0).into(),
                };
                repos = repos.push(
                    column![
                        row![
                            text_field("C:\\path\\to\\repo", path, move |value| {
                                Message::FormRepo(index, value)
                            }),
                            button(labeled(Icon::Folder, "Browse", MUTED))
                                .padding([9, 12])
                                .style(ghost(true))
                                .on_press(Message::FormBrowse(index)),
                            icon_button(Icon::Close, Message::FormRemoveRepo(index)),
                        ]
                        .spacing(8)
                        .align_y(Center),
                        verdict
                    ]
                    .spacing(6),
                );
            }
            repos = repos.push(
                button(labeled(Icon::Plus, "Add another repo", MUTED))
                    .padding([7, 12])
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
            const CHIEFS: [(&str, &str); 5] = [
                ("Claude Fable", "claude:fable"),
                ("Claude Opus", "claude:opus"),
                ("Claude Sonnet", "claude:sonnet"),
                ("Codex", "codex"),
                ("Gemini Pro", "gemini:pro"),
            ];
            const WORKERS: [(&str, &str); 4] = [
                ("Claude Haiku", "claude:haiku"),
                ("Claude Sonnet", "claude:sonnet"),
                ("Codex", "codex"),
                ("Gemini Flash", "gemini:flash"),
            ];
            content = content.push(title(
                "Build your team",
                "Your smartest model plans and manages. Cheaper, faster models do the tasks. They can come from different tools.",
            ));
            let chiefs = Row::with_children(CHIEFS.iter().map(|&(label, spec)| {
                model_chip(
                    app,
                    label,
                    spec,
                    form.chief.trim() == spec,
                    Message::FormChief(spec.to_owned()),
                )
            }))
            .spacing(6)
            .wrap();
            let picked: Vec<&str> = form.workers.split(',').map(str::trim).collect();
            let workers = Row::with_children(WORKERS.iter().map(|&(label, spec)| {
                model_chip(
                    app,
                    label,
                    spec,
                    picked.contains(&spec),
                    Message::FormToggleWorker(spec.to_owned()),
                )
            }))
            .spacing(6)
            .wrap();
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
                ))
                .push(setting(
                    "Full access",
                    "Off: agents may read and edit files and run git and gh. On: they may run any command, which they need to run your tests.",
                    switch(form.full_access, Message::FormToggleAccess),
                ));
            let advanced_label = if form.advanced {
                "Hide custom models"
            } else {
                "Type a custom model"
            };
            content = content.push(
                button(labeled(Icon::Settings, advanced_label, MUTED))
                    .padding([7, 12])
                    .style(ghost(false))
                    .on_press(Message::FormToggleAdvanced),
            );
            if form.advanced {
                content = content
                    .push(field(
                        "Orchestrator model",
                        "Written as tool:model, for example claude:opus or codex:gpt-5.",
                        text_field("claude:fable", &form.chief, Message::FormChief),
                    ))
                    .push(field(
                        "Worker models",
                        "Separated by commas.",
                        text_field(
                            "claude:haiku, claude:sonnet",
                            &form.workers,
                            Message::FormWorkers,
                        ),
                    ));
            }
        }
        _ => {
            const IDEAS: [&str; 3] = [
                "Read the repos and tell me what this project is and what state it is in.",
                "List the open GitHub issues and propose a plan to close the top three.",
                "Find the three riskiest bugs and open an issue for each.",
            ];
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
                .on_submit(Message::FormCreateStart)
                .padding(13)
                .size(15)
                .style(input),
            );
            let mut ideas = column![section("OR START WITH ONE OF THESE")].spacing(8);
            for idea in IDEAS {
                ideas = ideas.push(
                    button(
                        row![
                            icon(Icon::Chat, 14.0, VIOLET),
                            text(idea).size(13).color(TEXT)
                        ]
                        .spacing(10)
                        .align_y(Center),
                    )
                    .width(Fill)
                    .padding([10, 12])
                    .style(ghost(form.first == idea))
                    .on_press(Message::FormFirst(idea.to_owned())),
                );
            }
            content = content.push(ideas);
        }
    }

    if let Some(error) = &form.error {
        content = content.push(fact(Icon::Alert, error.clone(), RED));
    }
    let mut nav = Row::new().spacing(10).align_y(Center);
    if form.step > 0 {
        nav = nav.push(
            button(labeled(Icon::Back, "Back", MUTED))
                .padding([10, 16])
                .style(ghost(true))
                .on_press(Message::FormStep(form.step - 1)),
        );
    }
    nav = nav.push(
        button(text("Cancel").size(14))
            .padding([10, 16])
            .style(ghost(false))
            .on_press(Message::FormCancel),
    );
    nav = nav.push(space::horizontal());
    if form.step < 3 {
        nav = nav.push(
            button(text(next_label).size(14).font(bold()))
                .padding([10, 22])
                .style(solid(VIOLET))
                .on_press(Message::FormStep(form.step + 1)),
        );
    } else {
        let start = !form.first.trim().is_empty();
        nav = nav
            .push(
                button(text("Create without a task").size(14))
                    .padding([10, 16])
                    .style(ghost(true))
                    .on_press(Message::FormCreate),
            )
            .push(
                button(labeled(Icon::Send, "Create and start", Color::BLACK))
                    .padding([10, 18])
                    .style(solid(VIOLET))
                    .on_press_maybe(start.then_some(Message::FormCreateStart)),
            );
    }
    content = content.push(nav);
    scrollable(container(content).padding(36).center_x(Fill))
        .width(Fill)
        .height(Fill)
        .into()
}
