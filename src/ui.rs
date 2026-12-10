//! Everything drawn on screen: the project list, the map with its boards,
//! the chat, the card popup, the settings page and the new-project form.

use iced::widget::{
    Column, Row, Space, button, canvas, center, column, container, mouse_area, opaque, row, rule,
    scrollable, space, stack, text, text_input,
};
use iced::{Center, Color, Element, Fill, Length, Padding};

use crate::icons::{Icon, icon, logo};
use crate::map::{self, Flow, MapView, Mood, Node};
use crate::model::{Agent, Card, Column as Lane, Entry, Project, Role, Who, ago};
use crate::style::{
    BG, BLUE, CARD, GREEN, LANE, LINE, MUTED, ORANGE, PANEL, RED, TEXT, VIOLET, bold, card,
    column_color, ghost, input, line, mix, panel, solid,
};
use crate::{App, Form, Message, Settings};

/// Every pane starts with a bar of this height, so their lines meet.
const BAR: f32 = 64.0;
const SIDEBAR: f32 = 232.0;
const CHAT: f32 = 372.0;
const PAD: f32 = 20.0;
const GAP: f32 = 20.0;
const LANE_GAP: f32 = 12.0;
/// A board narrower than this shows its four lanes two by two.
const WIDE_BOARD: f32 = 780.0;
const MIN_BOARD: f32 = 380.0;
/// "All" shows at most this many boards side by side.
const MAX_BOARDS: usize = 3;

type El<'a> = Element<'a, Message>;

pub fn view(app: &App) -> El<'_> {
    let mut layout = row![sidebar(app), vline()].height(Fill);
    layout = match (&app.form, &app.settings, app.project()) {
        (Some(form), _, _) => layout.push(form_view(form)),
        (None, Some(settings), Some(project)) => layout.push(settings_view(app, settings, project)),
        (None, _, Some(project)) => layout
            .push(project_view(app, project))
            .push(vline())
            .push(chat(app, project)),
        (None, _, None) => layout.push(welcome()),
    };
    let base: El<'_> = container(layout)
        .width(Fill)
        .height(Fill)
        .style(panel(BG, BG, 0.0))
        .into();

    let popup = app.popup().and_then(|(card_id, progress)| {
        let project = app.project()?;
        let item = project.cards.iter().find(|c| c.id == card_id)?;
        Some(card_popup(project, item, progress))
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

fn lane_icon(lane: Lane) -> Icon {
    match lane {
        Lane::Working => Icon::Code,
        Lane::InReview => Icon::Eye,
        Lane::NeedsYou => Icon::User,
        Lane::Ready => Icon::CheckCircle,
    }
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

fn welcome<'a>() -> El<'a> {
    let content = column![
        logo(56.0),
        text("One chat. A whole team of agents.")
            .size(26)
            .font(bold()),
        text("Pick your repos. You talk to one orchestrator; it plans the work, keeps it on GitHub as issues, and runs a team lead per repo with workers that open pull requests.")
            .size(14)
            .color(MUTED),
        button(labeled(Icon::Plus, "New project", Color::BLACK))
            .padding([10, 18])
            .style(solid(VIOLET))
            .on_press(Message::NewProject),
    ]
    .spacing(18)
    .max_width(520);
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

fn project_view<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let count = |lane: Lane| project.cards.iter().filter(|c| c.column == lane).count();
    let running = project.agents.iter().filter(|a| a.busy).count();
    let mut stats = row![pill(format!("{running} agents running"), BLUE)].spacing(8);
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
        let mut content = column![map_canvas(app, project, &shown, width)].spacing(14);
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

fn map_canvas<'a>(app: &'a App, project: &'a Project, shown: &[usize], width: f32) -> El<'a> {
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
    let mut leads = Vec::new();
    let mut flows = Vec::new();
    for (index, repo) in project.repos.iter().enumerate() {
        let Some(agent) = project.lead_of(index) else {
            continue;
        };
        let workers = project.cards.iter().filter(|c| c.repo == index).count();
        leads.push(Node {
            id: agent.id,
            x: width * (index as f32 + 0.5) / repo_count,
            title: repo.name.clone(),
            subtitle: format!("{workers} tasks  ·  {}", state_word(agent)),
            mood: mood(agent),
            selected: app.selected == Some(agent.id),
            dim: !shown.contains(&index),
        });
        flows.push(Flow {
            pulse: app.pulse(agent.id),
            stream: agent.busy,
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

fn board<'a>(
    app: &'a App,
    project: &'a Project,
    repo: usize,
    board_width: f32,
    titled: bool,
) -> El<'a> {
    let wide = board_width >= WIDE_BOARD;
    let per_row = if wide { 4.0 } else { 2.0 };
    let lane_width = (board_width - (per_row - 1.0) * LANE_GAP) / per_row;
    let lane_view = |lane: Lane| -> El<'a> {
        let cards: Vec<&Card> = project
            .cards
            .iter()
            .filter(|c| c.repo == repo && c.column == lane)
            .collect();
        let tint = column_color(lane);
        let head = row![
            icon(lane_icon(lane), 15.0, tint),
            text(lane.title()).size(13).font(bold()),
            space::horizontal(),
            text(cards.len().to_string()).size(12).color(MUTED),
        ]
        .spacing(8)
        .align_y(Center);
        let mut list = column![head].spacing(10);
        if cards.is_empty() {
            list = list.push(text(lane.hint()).size(12).color(MUTED.scale_alpha(0.55)));
        }
        for item in cards {
            list = list.push(card_view(app, item));
        }
        container(list)
            .width(lane_width)
            .padding(12)
            .style(panel(LANE, LANE, 14.0))
            .into()
    };
    let lanes: El<'a> = if wide {
        Row::with_children(Lane::ALL.iter().map(|&lane| lane_view(lane)))
            .spacing(LANE_GAP)
            .into()
    } else {
        column![
            row![lane_view(Lane::Working), lane_view(Lane::InReview)].spacing(LANE_GAP),
            row![lane_view(Lane::NeedsYou), lane_view(Lane::Ready)].spacing(LANE_GAP),
        ]
        .spacing(LANE_GAP)
        .into()
    };
    let mut content = Column::new().spacing(10).width(board_width);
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
    content.push(lanes).into()
}

/// One line with an icon, used on cards and in the popup.
fn fact<'a>(which: Icon, label: String, color: Color) -> El<'a> {
    row![icon(which, 13.0, color), text(label).size(12).color(color)]
        .spacing(6)
        .align_y(Center)
        .into()
}

fn card_view<'a>(app: &'a App, item: &'a Card) -> El<'a> {
    let accent = column_color(item.column);
    let mut facts = row![fact(Icon::Branch, item.branch.clone(), MUTED)].spacing(12);
    if let Some(pr) = &item.pr {
        facts = facts.push(fact(Icon::PullRequest, format!("#{}", pr.number), TEXT));
    }
    let mut foot = row![text(&item.label).size(12).color(accent).width(Fill)]
        .spacing(8)
        .align_y(Center);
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
    let body = column![
        text(&item.title).size(14).font(bold()),
        facts,
        hline(),
        foot
    ]
    .spacing(9);
    button(body)
        .width(Fill)
        .padding(12)
        .style(card(item.column, app.selected == Some(item.worker)))
        .on_press(Message::OpenCard(item.id))
        .into()
}

// ----------------------------------------------------------- card popup

/// The details of one card, on top of everything. `progress` goes from 0 to
/// 1 while it slides in.
fn card_popup<'a>(project: &'a Project, item: &'a Card, progress: f32) -> El<'a> {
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
    let (title, hint) = match &agent.role {
        Role::Chief => (
            "Orchestrator".to_owned(),
            "Tell the orchestrator what to build…",
        ),
        Role::Lead { repo } => {
            let name = project.repos.get(*repo).map(|r| r.name.as_str());
            (
                format!("Team lead · {}", name.unwrap_or_default()),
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
            "Message this worker…",
        ),
    };
    let mut head = Row::new().spacing(10).align_y(Center);
    if Some(agent.id) != chief_id
        && let Some(chief) = chief_id
    {
        head = head.push(icon_button(Icon::Back, Message::SelectAgent(chief)));
    } else {
        head = head.push(icon(Icon::Chat, 18.0, VIOLET));
    }
    head = head.push(
        column![
            text(title).size(15).font(bold()),
            text(format!("{}  ·  {}", agent.name, agent.spec.label()))
                .size(12)
                .color(MUTED),
        ]
        .spacing(2)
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

    let skip = agent.transcript.len().saturating_sub(80);
    let mut log = Column::new().spacing(10).padding(PAD);
    if agent.transcript.is_empty() {
        let help = if agent.role == Role::Chief {
            "This is your one chat. Say what you want in plain words, for example:\n\n\"Add gift cards: buy one on the web, redeem it in the mobile app.\"\n\nThe orchestrator writes a plan, the team leads turn it into GitHub issues, and workers open the pull requests."
        } else {
            "No messages yet. Write below to talk to this agent directly."
        };
        log = log.push(text(help).size(13).color(MUTED));
    }
    for entry in &agent.transcript[skip..] {
        log = log.push(entry_view(entry, 4000));
    }
    if agent.busy {
        let doing = if agent.activity.is_empty() {
            "Thinking…".to_owned()
        } else {
            format!("{}…", agent.activity)
        };
        log = log.push(
            row![dot(BLUE), text(doing).size(12).color(BLUE)]
                .spacing(8)
                .align_y(Center),
        );
    } else if !agent.inbox.is_empty() {
        log = log.push(
            text("Queued, waiting for a free slot…")
                .size(12)
                .color(MUTED),
        );
    }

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

    let content = column![
        bar(head),
        hline(),
        scrollable(log).height(Fill).width(Fill).anchor_bottom(),
        hline(),
        container(composer).padding(14),
    ];
    container(content)
        .width(CHAT)
        .height(Fill)
        .style(panel(PANEL, PANEL, 0.0))
        .into()
}

/// One message. Long ones are cut to `limit` characters.
fn entry_view(entry: &Entry, limit: usize) -> El<'_> {
    let (name, color, fill) = match &entry.who {
        Who::User => ("You".to_owned(), VIOLET, mix(CARD, VIOLET, 0.16)),
        Who::Agent => ("Agent".to_owned(), GREEN, CARD),
        Who::From(from) => (format!("from {from}"), BLUE, LANE),
        Who::System => ("App".to_owned(), ORANGE, LANE),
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

fn form_view(form: &Form) -> El<'_> {
    let mut repos = Column::new().spacing(8);
    for (index, path) in form.repos.iter().enumerate() {
        repos = repos.push(
            row![
                text_field("C:\\path\\to\\repo", path, move |value| Message::FormRepo(
                    index, value
                )),
                button(labeled(Icon::Folder, "Browse", MUTED))
                    .padding([9, 12])
                    .style(ghost(true))
                    .on_press(Message::FormBrowse(index)),
                icon_button(Icon::Close, Message::FormRemoveRepo(index)),
            ]
            .spacing(8)
            .align_y(Center),
        );
    }
    repos = repos.push(
        button(labeled(Icon::Plus, "Add another repo", MUTED))
            .padding([7, 12])
            .style(ghost(true))
            .on_press(Message::FormAddRepo),
    );

    let advanced_label = if form.advanced {
        "Hide advanced settings"
    } else {
        "Advanced settings (models, permissions)"
    };
    let mut content = column![
        text("New project").size(24).font(bold()),
        text("Pick your repo folders and you are ready. Everything else has a good default.")
            .size(13)
            .color(MUTED),
        field(
            "Repos",
            "Folders that are git repos on GitHub. Each one gets its own team lead and board.",
            repos.into(),
        ),
        field(
            "Project name",
            "",
            text_field("My product", &form.name, Message::FormName)
        ),
        button(labeled(Icon::Settings, advanced_label, MUTED))
            .padding([7, 12])
            .style(ghost(false))
            .on_press(Message::FormToggleAdvanced),
    ]
    .spacing(20)
    .max_width(680);
    if form.advanced {
        content = content
            .push(field(
                "Orchestrator and team-lead model",
                "Use your best model here. Written as tool:model, for example claude:fable or codex.",
                text_field("claude:fable", &form.chief, Message::FormChief),
            ))
            .push(field(
                "Worker models",
                "Cheaper models that do the tasks, separated by commas. Leads pick one per task; the first is the default.",
                text_field("claude:haiku, claude:sonnet", &form.workers, Message::FormWorkers),
            ))
            .push(setting(
                "Full access",
                "Off: read and edit files, run git and gh only. On: run any command (needed to run tests, and for Codex workers).",
                switch(form.full_access, Message::FormToggleAccess),
            ));
    }
    if let Some(error) = &form.error {
        content = content.push(text(error).size(13).color(RED));
    }
    content = content.push(
        row![
            button(text("Create project").size(14).font(bold()))
                .padding([10, 18])
                .style(solid(VIOLET))
                .on_press(Message::FormCreate),
            button(text("Cancel").size(14))
                .padding([10, 18])
                .style(ghost(true))
                .on_press(Message::FormCancel),
        ]
        .spacing(10),
    );
    scrollable(container(content).padding(32).width(Fill))
        .width(Fill)
        .height(Fill)
        .into()
}
