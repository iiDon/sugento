//! The Plan tab: the plan, the filters, the tree of issues and the side panel
//! of one issue. What is listed is decided in `plan_view.rs`.

use std::path::Path;

use crate::focus::button;
use iced::widget::{column, pick_list, text_input};

use super::*;
use crate::github::Issue;
use crate::plan_view::{self, Group, Msg, Section, Work};

/// The width of the side panel.
const PANEL_W: f32 = 420.0;
/// The most comments the side panel draws, the newest ones.
const COMMENTS: usize = 30;

fn send(msg: Msg) -> Message {
    Message::Plan(msg)
}

/// The card on an issue: the newest one that is not merged or ended yet.
fn card_of<'a>(project: &'a Project, repo: usize, issue: &Issue) -> Option<&'a Card> {
    let on_it = |card: &&Card| card.repo == repo && card.issue == Some(issue.number);
    let mut cards = project.cards.iter().rev().filter(on_it);
    cards.find(|card| !card.is_over())
}

fn work(project: &Project, repo: usize, issue: &Issue) -> Work {
    let card = card_of(project, repo, issue);
    Work {
        worker: card.is_some(),
        needs_you: card.is_some_and(|card| status::of_card(project, card).needs_you()),
    }
}

/// The issues that are in, repo by repo.
fn listed<'a>(app: &'a App, project: &'a Project) -> Vec<plan_view::Repo<'a>> {
    let repos = project.repos.iter().enumerate();
    repos
        .filter_map(|(index, repo)| {
            let list = app.issues.get(&index)?;
            Some((index, repo.path.as_path(), list.as_slice()))
        })
        .collect()
}

pub(super) fn view<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let list = scrollable(
        column![
            overview_button(app, project),
            app.plan_view.overview.then(|| plan_box(project)),
            (app.plan_view.overview && !project.queue.is_empty()).then(|| queue_box(project)),
            updated(app, project),
            filters(app, project),
            tree(app, project),
        ]
        .spacing(sp::S14)
        .padding(PAD),
    )
    .width(Fill)
    .height(Fill);
    // Always a row, so the list keeps its scroll position when the panel opens.
    row![list, side_panel(app, project)].height(Fill).into()
}

/// Folds the plan and the task queue away, so the issues are in sight.
fn overview_button<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let arrow = if app.plan_view.overview {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let label = if project.queue.is_empty() {
        "The plan"
    } else {
        "The plan and task queue"
    };
    button(labeled(arrow, label, VIOLET))
        .padding([sp::S6, sp::S10])
        .style(nav(false))
        .on_press(send(Msg::Overview))
        .into()
}

/// The plan is the orchestrator's latest answer that reads like one. An
/// answer the user set aside with Retry (#34) only shows while there is no
/// other, so the box is not empty until the new answer comes.
fn plan_box<'a>(project: &'a Project) -> El<'a> {
    let mut said: Vec<&Entry> = project
        .chief()
        .map(|chief| {
            let answers = chief.transcript.iter();
            answers.filter(|entry| entry.who == Who::Agent).collect()
        })
        .unwrap_or_default();
    if said.iter().any(|entry| !entry.replaced) {
        said.retain(|entry| !entry.replaced);
    }
    let plan = said
        .iter()
        .rev()
        .find(|entry| entry.text.to_lowercase().contains("plan"))
        .or(said.last());
    container(
        column![
            row![
                icon(Icon::Cpu, icon_size::MD, VIOLET),
                text("The plan").size(text_size::TITLE).font(bold()),
                space::horizontal(),
                text("from the orchestrator").size(text_size::CAPTION).color(MUTED),
            ]
            .spacing(sp::S8)
            .align_y(Center),
            match plan {
                Some(entry) => rich(&entry.text),
                None => text(
                    "No plan yet. Tell the orchestrator what you want to build, and its plan shows here."
                )
                .size(text_size::LABEL)
                .color(MUTED)
                .into(),
            },
        ]
        .spacing(sp::S12),
    )
    .width(Fill)
    .padding(sp::S18)
    .style(note_box(VIOLET))
    .into()
}

/// How old the list is, and the button that asks GitHub again.
fn updated<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let repos: Vec<(&str, &Path)> = project
        .repos
        .iter()
        .map(|repo| (repo.name.as_str(), repo.path.as_path()))
        .collect();
    let status = app.plan.status(&repos, crate::model::now());
    row![
        text(status.text)
            .size(text_size::CAPTION)
            .color(if status.failed { ORANGE } else { MUTED })
            .width(Fill),
        button(
            row![
                icon(Icon::Refresh, icon_size::SM, MUTED),
                text(if status.refreshing {
                    "Refreshing…"
                } else {
                    "Refresh"
                })
                .size(text_size::CAPTION)
                .color(TEXT),
            ]
            .spacing(sp::S6)
            .align_y(Center),
        )
        .padding(sp::BUTTON_SM)
        .style(nav(false))
        .on_press_maybe((!status.refreshing).then_some(Message::RefreshPlan)),
    ]
    .spacing(sp::S12)
    .align_y(Center)
    .into()
}

fn chip<'a>(label: &'a str, on: bool, message: Message) -> El<'a> {
    button(text(label).size(text_size::CAPTION))
        .padding(sp::BUTTON_SM)
        .style(nav(on))
        .on_press(message)
        .into()
}

/// A drop-down whose first line means "do not filter".
fn choice<'a>(
    all: &'static str,
    mut options: Vec<String>,
    picked: &Option<String>,
    to: fn(Option<String>) -> Msg,
) -> El<'a> {
    // Keep a choice that no issue has any more, so it can be seen and undone.
    if let Some(picked) = picked
        && !options.contains(picked)
    {
        options.push(picked.clone());
    }
    options.insert(0, all.to_owned());
    let shown = picked.clone().unwrap_or_else(|| all.to_owned());
    pick_list(options, Some(shown), move |value: String| {
        send(to((value != all).then_some(value)))
    })
    .text_size(text_size::CAPTION)
    .padding(sp::BUTTON_SM)
    .style(|theme, status| {
        let mut look = pick_list::default(theme, status);
        look.background = CARD.into();
        look.border = iced::Border {
            color: LINE,
            width: sp::HAIR,
            radius: radius::MD.into(),
        };
        look
    })
    .into()
}

fn filters<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let view = &app.plan_view;
    let issues = listed(app, project);
    let search = text_input("Search by title or number", &view.search)
        .on_input(|words| send(Msg::Search(words)))
        .padding([sp::S6, sp::S12])
        .size(text_size::LABEL)
        .style(input);
    let narrow = row![
        choice(
            "All priorities",
            plan_view::choices(&issues, plan_view::priority),
            &view.priority,
            Msg::Priority,
        ),
        choice(
            "All areas",
            plan_view::choices(&issues, plan_view::area),
            &view.area,
            Msg::Area,
        ),
        choice(
            "All releases",
            plan_view::choices(&issues, |issue| issue.milestone.as_deref()),
            &view.release,
            Msg::Release,
        ),
        toggle_chip(words::HAS_WORKER, view.has_worker, send(Msg::HasWorker)),
        toggle_chip(words::NEEDS_YOU, view.needs_you, send(Msg::NeedsYou)),
        toggle_chip(words::SHOW_CLOSED, view.closed, send(Msg::Closed)),
        view.filtering()
            .then(|| chip(words::CLEAR_FILTERS, false, send(Msg::ClearFilters))),
    ]
    .spacing(sp::S6)
    .align_y(Center)
    .wrap();
    let group = |label, which| chip(label, view.group == which, send(Msg::Group(which)));
    let arrange = row![
        text("Group by").size(text_size::CAPTION).color(MUTED),
        group("Parent", Group::Parent),
        group("Release", Group::Release),
        group("State", Group::State),
        space::horizontal(),
        chip(
            if view.newest {
                "Sort: newest"
            } else {
                "Sort: priority"
            },
            false,
            send(Msg::Newest),
        ),
    ]
    .spacing(sp::S6)
    .align_y(Center);
    column![search, narrow, arrange].spacing(sp::S8).into()
}

fn tree<'a>(app: &'a App, project: &'a Project) -> El<'a> {
    let view = &app.plan_view;
    let repos = listed(app, project);
    let sections = view.sections(&repos, |repo, issue| work(project, repo, issue));
    let mut table = Column::new();
    // Grey bars where the first answer will show.
    let waiting = project
        .repos
        .iter()
        .enumerate()
        .any(|(i, repo)| !app.issues.contains_key(&i) && app.plan.loading(&repo.path));
    if sections.is_empty() && !waiting {
        let nothing = if repos.is_empty() {
            "No issues to show yet."
        } else if view.filtering() {
            "No issue matches these filters."
        } else {
            "No open issues."
        };
        table = table.push(
            container(text(nothing).size(text_size::CAPTION).color(MUTED))
                .padding([sp::S12, sp::S14]),
        );
    }
    let many = project.repos.len() > 1;
    let mut named = None;
    for section in sections {
        table = headings(table, project, &section, view.group, many, &mut named);
        for line in section.lines {
            table = table
                .push(hline())
                .push(issue_line(app, project, &line, view.group, many));
        }
    }
    if waiting {
        for wide in [360.0, 280.0, 420.0, 310.0] {
            let bar = LINE;
            table = table.push(hline()).push(
                container(container(Space::new().width(wide).height(10)).style(panel(
                    bar,
                    bar,
                    radius::ROUND,
                )))
                .padding([sp::S12, sp::S14]),
            );
        }
    }
    container(table)
        .width(Fill)
        .padding(sp::HAIR)
        .clip(true)
        .style(panel(CARD, LINE, radius::LG))
        .into()
}

/// The repo name above its part of the tree, and the section's own title.
fn headings<'a>(
    mut table: Column<'a, Message>,
    project: &'a Project,
    section: &Section,
    group: Group,
    many: bool,
    named: &mut Option<usize>,
) -> Column<'a, Message> {
    let heading = |content: El<'a>, tint: Color| {
        container(content)
            .width(Fill)
            .padding([sp::S8, sp::S14])
            .style(panel(mix(PANEL, tint, 0.06), Color::TRANSPARENT, 0.0))
    };
    let first = section.lines.first().map(|line| line.repo);
    if many && group == Group::Parent && *named != first {
        *named = first;
        if let Some(repo) = first.and_then(|index| project.repos.get(index)) {
            let name = row![
                icon(Icon::Folder, icon_size::SM, MUTED),
                text(&repo.name).size(text_size::LABEL).font(bold()),
            ]
            .spacing(sp::S8)
            .align_y(Center);
            table = table.push(heading(name.into(), VIOLET));
        }
    }
    if !section.title.is_empty() {
        let mut label = section.title.clone();
        if group != Group::Parent {
            label = format!("{label} · {}", section.lines.len());
        }
        let title = text(label).size(SMALL).font(bold()).color(MUTED);
        table = table.push(heading(title.into(), TEXT));
    }
    table
}

/// "2 of 5 done" with a bar.
fn progress<'a>(done: u32, total: u32) -> El<'a> {
    const WIDE: f32 = 90.0;
    let part = |width: f32, ink: Color| {
        container(Space::new().width(width).height(6)).style(panel(ink, ink, radius::ROUND))
    };
    let lit = WIDE * (done.min(total) as f32 / total.max(1) as f32);
    row![
        stack![
            part(WIDE, VIOLET.scale_alpha(alpha::FILL)),
            part(lit, VIOLET)
        ],
        text(format!("{done} of {total} done"))
            .size(text_size::CAPTION)
            .color(MUTED),
    ]
    .spacing(sp::S8)
    .align_y(Center)
    .into()
}

/// One chip per linked pull request, with its state.
fn pr_pills<'a>(project: &Project, repo: usize, issue: &Issue) -> Vec<El<'a>> {
    let on_card = |number: u64| {
        let cards = project.cards.iter().filter(|card| card.repo == repo);
        let mut prs = cards.filter_map(|card| card.pr.as_ref());
        prs.find(|pr| pr.number == number)
            .map(|pr| pr.state.clone())
    };
    issue
        .prs
        .iter()
        .enumerate()
        .map(|(at, &number)| {
            let state = issue
                .pr_states
                .get(at)
                .cloned()
                .or_else(|| on_card(number))
                .unwrap_or_default();
            let (word, color) = match state.as_str() {
                "OPEN" => (" open", GREEN),
                "DRAFT" => (" draft", MUTED),
                "MERGED" => (" merged", VIOLET),
                "CLOSED" => (" closed", RED),
                _ => ("", MUTED),
            };
            pill(format!("PR #{number}{word}"), color)
        })
        .collect()
}

/// The chips every issue gets, in a line of the tree and in the side panel.
fn tags<'a>(project: &Project, repo: usize, issue: &Issue) -> Vec<El<'a>> {
    let mut tags = Vec::new();
    if let Some(label) = plan_view::priority(issue) {
        let color = if label.starts_with("P1") {
            RED
        } else if label.starts_with("P2") {
            ORANGE
        } else {
            MUTED
        };
        tags.push(pill(label.to_owned(), color));
    }
    if let Some(area) = plan_view::area(issue) {
        tags.push(pill(area.to_owned(), BLUE));
    }
    if let Some(release) = &issue.milestone {
        tags.push(pill(release.clone(), MUTED));
    }
    tags.extend(pr_pills(project, repo, issue));
    tags
}

/// The worker's card on an issue: a button that opens it.
fn card_button<'a>(project: &'a Project, card: &'a Card) -> El<'a> {
    let color = column_color(card.kind);
    let who = project.agents.iter().find(|agent| agent.id == card.worker);
    let column = project
        .column_for(card)
        .map_or_else(|| card.kind.title().to_owned(), |at| at.name.clone());
    let label = match who {
        Some(agent) => format!("{} · {column}", agent.name),
        None => column,
    };
    button(text(label).size(SMALL).font(bold()).color(color))
        .padding(sp::BUTTON_SM)
        .style(move |_, status| {
            let lit = matches!(status, button::Status::Hovered | button::Status::Pressed);
            iced::widget::button::Style {
                background: Some(
                    color
                        .scale_alpha(if lit { alpha::FILL } else { alpha::TINT })
                        .into(),
                ),
                border: iced::Border {
                    color: color.scale_alpha(alpha::STRONG),
                    width: sp::HAIR,
                    radius: radius::ROUND.into(),
                },
                ..Default::default()
            }
        })
        .on_press(Message::OpenCard(card.id))
        .into()
}

fn state_icon<'a>(issue: &Issue) -> El<'a> {
    if issue.open {
        icon(Icon::Alert, icon_size::MD, GREEN)
    } else {
        icon(Icon::CheckCircle, icon_size::MD, VIOLET)
    }
}

fn issue_line<'a>(
    app: &'a App,
    project: &'a Project,
    line: &plan_view::Line<'a>,
    group: Group,
    many: bool,
) -> El<'a> {
    let issue = line.issue;
    let Some(repo) = project.repos.get(line.repo) else {
        return Space::new().into();
    };
    let key = (repo.path.clone(), issue.number);
    let fold: El<'a> = if line.parent {
        let arrow = if line.unfolded {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        button(icon(arrow, icon_size::SM, TEXT))
            .padding([sp::S4, sp::S4])
            .style(nav(false))
            .on_press(send(Msg::Fold(key.0.clone(), key.1)))
            .into()
    } else {
        Space::new().width(21).into()
    };
    let mut title = row![
        state_icon(issue),
        text(&issue.title).size(text_size::LABEL).color(TEXT),
        text(format!("#{}", issue.number))
            .size(text_size::LABEL)
            .color(MUTED),
    ]
    .spacing(sp::S8)
    .align_y(Center);
    // Outside the tree by parent, a line does not say which repo it is from.
    if many && group != Group::Parent {
        title = title.push(text(&repo.name).size(SMALL).color(MUTED));
    }
    let selected = app.plan_view.selected.as_ref() == Some(&key);
    let open = button(title)
        .width(Fill)
        .padding([sp::S4, sp::S6])
        .style(nav(selected))
        .on_press(send(Msg::Show(key.0, key.1)));
    let mut tags = tags(project, line.repo, issue);
    if issue.sub_total > 0 {
        tags.insert(0, progress(issue.sub_done, issue.sub_total));
    }
    if let Some(card) = card_of(project, line.repo, issue) {
        tags.push(card_button(project, card));
    }
    let indent = line.depth as f32 * 22.0;
    let mut cell = column![
        row![Space::new().width(indent), fold, open]
            .spacing(sp::S4)
            .align_y(Center)
    ]
    .spacing(sp::S2);
    if !tags.is_empty() {
        // Under the title, so nothing is cut off when the window is narrow.
        cell = cell.push(row![
            Space::new().width(indent + 51.0),
            Row::with_children(tags)
                .spacing(sp::S6)
                .align_y(Center)
                .wrap(),
        ]);
    }
    container(cell)
        .width(Fill)
        .padding([sp::S6, sp::S10])
        .into()
}

/// The text and comments of the picked issue.
fn side_panel<'a>(app: &'a App, project: &'a Project) -> Option<El<'a>> {
    let (path, number) = app.plan_view.selected.as_ref()?;
    let repo = project.repos.iter().position(|repo| &repo.path == path)?;
    let issue = app
        .issues
        .get(&repo)?
        .iter()
        .find(|i| i.number == *number)?;
    let talk = app.plan_view.talks.get(&(path.clone(), *number));

    let mut body = column![
        row![
            state_icon(issue),
            text(format!("#{}", issue.number))
                .size(text_size::LABEL)
                .color(MUTED),
            space::horizontal(),
            icon_button(Icon::Close, send(Msg::Hide)),
        ]
        .spacing(sp::S8)
        .align_y(Center),
        text(&issue.title).size(text_size::SUBHEAD).font(bold()),
    ]
    .spacing(sp::S10);
    let tags = tags(project, repo, issue);
    if !tags.is_empty() {
        body = body.push(Row::with_children(tags).spacing(sp::S6).wrap());
    }
    let card = card_of(project, repo, issue);
    let on_github = (!issue.url.is_empty()).then(|| {
        button(labeled(Icon::Open, "Open on GitHub", MUTED))
            .padding(sp::BUTTON_SM)
            .style(nav(false))
            .on_press(Message::Open(issue.url.clone()))
    });
    body = body.push(
        row![card.map(|card| card_button(project, card)), on_github]
            .spacing(sp::S8)
            .align_y(Center),
    );
    body = body.push(hline());
    let note = |words: String, color: Color| text(words).size(text_size::LABEL).color(color);
    if let Some(error) = talk.and_then(|talk| talk.error.as_ref()) {
        let first = error.lines().next().unwrap_or_default();
        body = body.push(note(format!("GitHub could not be read. ({first})"), ORANGE));
    }
    match talk.and_then(|talk| talk.detail.as_ref()) {
        Some(detail) => {
            body = body.push(if detail.body.is_empty() {
                note("No description.".to_owned(), MUTED).into()
            } else {
                rich(&detail.body)
            });
            let skipped = detail.comments.len().saturating_sub(COMMENTS);
            if skipped > 0 {
                let older = format!("{skipped} older comments are on GitHub.");
                body = body.push(note(older, MUTED));
            }
            for (who, said) in &detail.comments[skipped..] {
                body = body.push(
                    container(
                        column![text(who).size(SMALL).font(bold()).color(MUTED), rich(said)]
                            .spacing(sp::S6),
                    )
                    .width(Fill)
                    .padding(sp::S12)
                    .style(panel(CARD, LINE, radius::LG)),
                );
            }
        }
        None if talk.is_none_or(|talk| talk.error.is_none()) => {
            body = body.push(note("Loading from GitHub…".to_owned(), MUTED));
        }
        None => {}
    }
    Some(
        container(scrollable(body.padding(PAD)).height(Fill))
            .width(PANEL_W)
            .height(Fill)
            .style(panel(PANEL, LINE, 0.0))
            .into(),
    )
}
