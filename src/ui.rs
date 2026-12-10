//! Everything drawn on screen: the project list, the map with its boards,
//! the chat with the picked agent, and the new-project form.

use iced::widget::{
    Column, Row, Space, button, canvas, column, container, row, rule, scrollable, space, text,
    text_input,
};
use iced::{Center, Color, Element, Fill, Length};

use crate::map::{self, MapView, Node};
use crate::model::{Agent, Card, Column as Lane, Entry, Project, Role, Who, ago};
use crate::style::{
    BG, BLUE, CARD, GREEN, LINE, MUTED, ORANGE, PANEL, RED, TEXT, VIOLET, bold, card, column_color,
    ghost, panel, solid,
};
use crate::{App, Form, Message};

/// One repo's board is as wide as the window allows, between these limits.
/// Below `WIDE_BOARD` its four lanes are shown two by two.
const MIN_BOARD: f32 = 400.0;
const MAX_BOARD: f32 = 1040.0;
const WIDE_BOARD: f32 = 760.0;
const GAP: f32 = 24.0;
const PADDING: f32 = 20.0;
const LANE_GAP: f32 = 12.0;

pub fn view(app: &App) -> Element<'_, Message> {
    let mut layout = row![sidebar(app)].height(Fill);
    layout = match (&app.form, app.project()) {
        (Some(form), _) => layout.push(form_view(form)),
        (None, Some(project)) => layout
            .push(project_view(app, project))
            .push(chat(app, project)),
        (None, None) => layout.push(welcome()),
    };
    container(layout)
        .width(Fill)
        .height(Fill)
        .style(panel(BG, BG, 0.0))
        .into()
}

fn dot<'a>(color: Color) -> Element<'a, Message> {
    container(Space::new().width(8).height(8))
        .style(panel(color, color, 4.0))
        .into()
}

fn sidebar(app: &App) -> Element<'_, Message> {
    let mut list = column![
        text("Sugento").size(24).font(bold()),
        text("One chat. A whole team of agents.")
            .size(12)
            .color(MUTED),
        Space::new().height(16),
        text("PROJECTS").size(11).color(MUTED),
    ]
    .spacing(6);
    for (index, project) in app.state.projects.iter().enumerate() {
        let active = app.form.is_none() && app.state.current == Some(index);
        list = list.push(
            button(text(&project.name).size(14))
                .width(Fill)
                .padding([8, 10])
                .style(ghost(active))
                .on_press(Message::SelectProject(index)),
        );
    }
    list = list.push(
        button(text("+ New project").size(14))
            .width(Fill)
            .padding([8, 10])
            .style(ghost(false))
            .on_press(Message::NewProject),
    );
    if let Some(notice) = &app.notice {
        list = list
            .push(space::vertical())
            .push(text(notice).size(12).color(ORANGE));
    }
    container(list)
        .width(230)
        .height(Fill)
        .padding(16)
        .style(panel(PANEL, LINE, 0.0))
        .into()
}

fn welcome<'a>() -> Element<'a, Message> {
    let content = column![
        text("Start with a project").size(26).font(bold()),
        text("Pick one or more repos. You talk to one orchestrator; it runs a team lead per repo, and the leads run workers.")
            .size(14)
            .color(MUTED),
        button(text("New project").size(14).font(bold()))
            .padding([10, 18])
            .style(solid(VIOLET))
            .on_press(Message::NewProject),
    ]
    .spacing(16)
    .max_width(520);
    container(content).center(Fill).into()
}

fn project_view<'a>(app: &'a App, project: &'a Project) -> Element<'a, Message> {
    let lane_count = |lane: Lane| project.cards.iter().filter(|c| c.column == lane).count();
    let running = project.agents.iter().filter(|a| a.busy).count();
    let summary = format!(
        "{running} agents running  ·  {} working  ·  {} need you  ·  {} in review  ·  {} ready",
        lane_count(Lane::Working),
        lane_count(Lane::NeedsYou),
        lane_count(Lane::InReview),
        lane_count(Lane::Ready),
    );
    let header = row![
        column![
            text(&project.name).size(20).font(bold()),
            text(summary).size(12).color(MUTED),
        ]
        .spacing(4)
        .width(Fill),
        button(text("Refresh GitHub").size(12))
            .padding([6, 12])
            .style(ghost(true))
            .on_press(Message::PollGithub),
    ]
    .align_y(Center)
    .padding([14, 20]);

    // The map and boards share one width, so each lead sits above its board.
    let body = iced::widget::responsive(move |size| {
        let count = project.repos.len().max(1) as f32;
        let free = size.width - 2.0 * PADDING - (count - 1.0) * GAP;
        let board_width = (free / count).clamp(MIN_BOARD, MAX_BOARD);
        let total = count * board_width + (count - 1.0) * GAP;
        scrollable(
            column![
                map_canvas(app, project, board_width, total),
                Row::with_children((0..project.repos.len()).map(|index| board(
                    app,
                    project,
                    index,
                    board_width
                )),)
                .spacing(GAP),
            ]
            .spacing(6)
            .padding(PADDING),
        )
        .direction(scrollable::Direction::Both {
            vertical: scrollable::Scrollbar::new(),
            horizontal: scrollable::Scrollbar::new(),
        })
        .width(Fill)
        .height(Fill)
        .into()
    });
    column![header, rule::horizontal(1), body]
        .width(Fill)
        .height(Fill)
        .into()
}

fn map_canvas<'a>(
    app: &'a App,
    project: &'a Project,
    board_width: f32,
    total: f32,
) -> Element<'a, Message> {
    let node = |agent: &Agent, x: f32, title: String| Node {
        id: agent.id,
        x,
        title,
        subtitle: agent.spec.label(),
        busy: agent.busy,
        needs_user: agent.needs_user,
        selected: app.selected == Some(agent.id),
    };
    let mut leads = Vec::new();
    let mut pulses = Vec::new();
    for (index, repo) in project.repos.iter().enumerate() {
        if let Some(agent) = project.lead_of(index) {
            let x = index as f32 * (board_width + GAP) + board_width / 2.0;
            leads.push(node(agent, x, repo.name.clone()));
            pulses.push(app.pulse(agent.id));
        }
    }
    let map_view = MapView {
        chief: project
            .chief()
            .map(|agent| node(agent, total / 2.0, "Orchestrator".to_owned())),
        leads,
        pulses,
        phase: app.phase,
    };
    canvas(map_view)
        .width(Length::Fixed(total))
        .height(Length::Fixed(map::HEIGHT))
        .into()
}

fn board<'a>(
    app: &'a App,
    project: &'a Project,
    repo: usize,
    board_width: f32,
) -> Element<'a, Message> {
    let wide = board_width >= WIDE_BOARD;
    let per_row = if wide { 4.0 } else { 2.0 };
    let lane_width = (board_width - (per_row - 1.0) * LANE_GAP) / per_row;
    let lane_view = |lane: Lane| -> Element<'a, Message> {
        let cards: Vec<&Card> = project
            .cards
            .iter()
            .filter(|c| c.repo == repo && c.column == lane)
            .collect();
        let head = row![
            dot(column_color(lane)),
            text(lane.title()).size(14).font(bold()),
            space::horizontal(),
            text(cards.len().to_string()).size(13).color(MUTED),
        ]
        .spacing(8)
        .align_y(Center);
        let mut list = column![head].spacing(10);
        if cards.is_empty() {
            list = list.push(text("Nothing here").size(12).color(MUTED.scale_alpha(0.5)));
        }
        for item in cards {
            list = list.push(card_view(app, item));
        }
        container(list)
            .width(lane_width)
            .padding(12)
            .style(panel(PANEL, LINE, 14.0))
            .into()
    };
    let lanes: Element<'a, Message> = if wide {
        Row::with_children(Lane::ALL.iter().map(|&lane| lane_view(lane)))
            .spacing(LANE_GAP)
            .into()
    } else {
        column![
            row![lane_view(Lane::Working), lane_view(Lane::NeedsYou)].spacing(LANE_GAP),
            row![lane_view(Lane::InReview), lane_view(Lane::Ready)].spacing(LANE_GAP),
        ]
        .spacing(LANE_GAP)
        .into()
    };
    container(lanes).width(board_width).into()
}

fn card_view<'a>(app: &'a App, item: &'a Card) -> Element<'a, Message> {
    let accent = column_color(item.column);
    let top = row![
        text(&item.title).size(14).font(bold()).width(Fill),
        button(text("x").size(12))
            .padding([0, 6])
            .style(ghost(false))
            .on_press(Message::DismissCard(item.id)),
    ]
    .spacing(6);
    let mut body = column![top, text(&item.branch).size(12).color(MUTED)].spacing(7);
    if let Some(pr) = &item.pr {
        body = body.push(text(format!("#{}", pr.number)).size(14).font(bold()));
    }
    let mut foot = row![text(&item.label).size(12).color(accent).width(Fill)]
        .spacing(8)
        .align_y(Center);
    if item.column == Lane::Ready && item.pr.is_some() {
        foot = foot.push(
            button(text("Merge").size(12).font(bold()))
                .padding([5, 10])
                .style(solid(GREEN))
                .on_press(Message::Merge(item.id)),
        );
    } else {
        foot = foot.push(text(ago(item.updated)).size(12).color(MUTED));
    }
    body = body.push(rule::horizontal(1)).push(foot);
    button(body)
        .width(Fill)
        .padding(12)
        .style(card(item.column, app.selected == Some(item.worker)))
        .on_press(Message::SelectAgent(item.worker))
        .into()
}

fn chat<'a>(app: &'a App, project: &'a Project) -> Element<'a, Message> {
    let Some(agent) = app.selected.and_then(|id| project.agent(id)) else {
        let hint = text("Click the orchestrator, a team lead or a card to chat with it.")
            .size(13)
            .color(MUTED);
        return container(hint)
            .width(380)
            .height(Fill)
            .padding(16)
            .style(panel(PANEL, LINE, 0.0))
            .into();
    };
    let title = match &agent.role {
        Role::Chief => "Orchestrator".to_owned(),
        Role::Lead { repo } => {
            let name = project.repos.get(*repo).map(|r| r.name.as_str());
            format!("Team lead · {}", name.unwrap_or_default())
        }
        Role::Worker { card, .. } => project
            .cards
            .iter()
            .find(|c| c.id == *card)
            .map(|c| c.title.clone())
            .unwrap_or_else(|| "Worker".to_owned()),
    };
    let mut head = row![
        column![
            text(title).size(16).font(bold()),
            text(format!("{}  ·  {}", agent.name, agent.spec.label()))
                .size(12)
                .color(MUTED),
        ]
        .spacing(3)
        .width(Fill)
    ]
    .align_y(Center);
    if agent.busy {
        head = head.push(
            button(text("Stop").size(12).font(bold()))
                .padding([5, 10])
                .style(solid(RED))
                .on_press(Message::Stop(agent.id)),
        );
    }

    let skip = agent.transcript.len().saturating_sub(80);
    let mut log = Column::new().spacing(10);
    if agent.transcript.is_empty() {
        log = log.push(
            text("No messages yet. Write below to give this agent work.")
                .size(13)
                .color(MUTED),
        );
    }
    for entry in &agent.transcript[skip..] {
        log = log.push(entry_view(entry));
    }
    if agent.busy {
        let doing = if agent.activity.is_empty() {
            "Thinking…".to_owned()
        } else {
            format!("{}…", agent.activity)
        };
        log = log.push(text(doing).size(12).color(BLUE));
    } else if !agent.inbox.is_empty() {
        log = log.push(
            text("Queued, waiting for a free slot…")
                .size(12)
                .color(MUTED),
        );
    }

    let input = row![
        text_input("Message this agent…", &app.input)
            .on_input(Message::Input)
            .on_submit(Message::Send)
            .padding(10)
            .size(14),
        button(text("Send").size(14).font(bold()))
            .padding([9, 14])
            .style(solid(VIOLET))
            .on_press(Message::Send),
    ]
    .spacing(8);

    let content = column![
        head,
        rule::horizontal(1),
        scrollable(log)
            .height(Fill)
            .width(Fill)
            .spacing(8)
            .anchor_bottom(),
        input,
    ]
    .spacing(12);
    container(content)
        .width(380)
        .height(Fill)
        .padding(16)
        .style(panel(PANEL, LINE, 0.0))
        .into()
}

fn entry_view(entry: &Entry) -> Element<'_, Message> {
    let (name, color, fill) = match &entry.who {
        Who::User => (
            "You".to_owned(),
            VIOLET,
            crate::style::mix(CARD, VIOLET, 0.14),
        ),
        Who::Agent => ("Agent".to_owned(), GREEN, CARD),
        Who::From(from) => (format!("from {from}"), BLUE, PANEL),
        Who::System => ("App".to_owned(), ORANGE, PANEL),
    };
    let body = column![
        text(name).size(11).color(color),
        text(&entry.text)
            .size(13)
            .color(TEXT)
            .shaping(text::Shaping::Advanced),
    ]
    .spacing(4);
    container(body)
        .width(Fill)
        .padding(10)
        .style(panel(fill, LINE, 10.0))
        .into()
}

fn field<'a>(label: &'a str, help: &'a str, input: Element<'a, Message>) -> Element<'a, Message> {
    let mut block = column![text(label).size(13).font(bold())].spacing(6);
    if !help.is_empty() {
        block = block.push(text(help).size(12).color(MUTED));
    }
    block.push(input).into()
}

fn form_view(form: &Form) -> Element<'_, Message> {
    let mut repos = Column::new().spacing(8);
    for (index, path) in form.repos.iter().enumerate() {
        repos = repos.push(
            row![
                text_input("C:\\path\\to\\repo", path)
                    .on_input(move |value| Message::FormRepo(index, value))
                    .padding(9)
                    .size(14),
                button(text("Browse").size(13))
                    .padding([8, 12])
                    .style(ghost(true))
                    .on_press(Message::FormBrowse(index)),
                button(text("Remove").size(13))
                    .padding([8, 12])
                    .style(ghost(false))
                    .on_press(Message::FormRemoveRepo(index)),
            ]
            .spacing(8)
            .align_y(Center),
        );
    }
    repos = repos.push(
        button(text("+ Add another repo").size(13))
            .padding([7, 12])
            .style(ghost(true))
            .on_press(Message::FormAddRepo),
    );

    let access = if form.full_access {
        "Full access: ON"
    } else {
        "Full access: OFF"
    };
    let access_fill = if form.full_access { ORANGE } else { MUTED };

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
            text_input("My product", &form.name)
                .on_input(Message::FormName)
                .padding(9)
                .size(14)
                .into(),
        ),
        button(
            text(if form.advanced {
                "Hide advanced settings"
            } else {
                "Advanced settings (models, permissions)"
            })
            .size(13)
        )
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
                text_input("claude:fable", &form.chief)
                    .on_input(Message::FormChief)
                    .padding(9)
                    .size(14)
                    .into(),
            ))
            .push(field(
                "Worker models",
                "Cheaper models that do the tasks, separated by commas. Leads pick one per task; the first is the default.",
                text_input("claude:haiku, claude:sonnet", &form.workers)
                    .on_input(Message::FormWorkers)
                    .padding(9)
                    .size(14)
                    .into(),
            ))
            .push(field(
                "What agents may do without asking",
                "OFF: read and edit files, run git and gh only. ON: run any command (needed to run tests, and for Codex workers).",
                button(text(access).size(13).font(bold()))
                    .padding([8, 14])
                    .style(solid(access_fill))
                    .on_press(Message::FormToggleAccess)
                    .into(),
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
