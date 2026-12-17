//! What the board draws around its columns: collapsed strips, the summary row
//! of column chips, the edge arrows and the "Your call" marker.

use std::time::Instant;

use crate::focus::button;
use iced::widget::{canvas, column, float, row, space};

use super::*;
use crate::board::{self, Span};

/// The height of the summary row above the boards. It is always there, so the
/// boards are laid out in what is left.
pub(super) const SUMMARY_H: f32 = CONTROL_H + 2.0 * sp::S4;

/// A column as it is drawn.
pub(super) struct Lane<'a> {
    pub column: &'a BoardColumn,
    /// Collapsed to a strip.
    pub folded: bool,
    /// Where it starts, from the left of the first one.
    pub x: f32,
    /// Its width once it has grown.
    pub width: f32,
    /// 0 to 1: how far it has grown in, or not yet shrunk away.
    pub grow: f32,
    pub closing: bool,
}

impl Lane<'_> {
    /// The width it takes right now.
    pub fn now(&self) -> f32 {
        self.width * self.grow
    }
}

/// Whether a column holds a card of these repos, or one is still leaving it.
fn empty(app: &App, project: &Project, repos: &[usize], column: u64) -> bool {
    !project
        .cards
        .iter()
        .any(|c| repos.contains(&c.repo) && project.column_for(c).is_some_and(|l| l.id == column))
        && repos
            .iter()
            .all(|&repo| app.ghosts(repo, column).is_empty())
}

/// The columns of a board laid out in `room` (before zoom), and the width
/// they take together with the lines between them. Open columns grow no
/// wider than `most`.
pub(super) fn lanes<'a>(
    app: &'a App,
    project: &'a Project,
    repos: &[usize],
    room: f32,
    viewport: f32,
    most: Option<f32>,
) -> (Vec<Lane<'a>>, f32) {
    let shown: Vec<&'a BoardColumn> = project
        .columns
        .iter()
        .filter(|column| project.shows(column))
        .collect();
    let pi = app.state.current.unwrap_or_default();
    let drawn = app.motion.drawn(pi, shown, Instant::now());
    let choice: Vec<Option<bool>> = drawn.iter().map(|d| d.column.folded).collect();
    let bare: Vec<bool> = drawn
        .iter()
        .map(|d| !d.closing && empty(app, project, repos, d.column.id))
        .collect();
    let folded = board::folds(room, &choice, &bare);
    let need = board::min_width(&folded);
    let width = match most {
        _ if need > room && need > viewport => board::page_width(viewport, &folded),
        _ if need > room => need,
        Some(most) => {
            let wide: f32 = folded
                .iter()
                .map(|&fold| if fold { board::STRIP } else { most })
                .sum();
            room.min(wide + folded.len().saturating_sub(1) as f32)
        }
        None => room,
    };
    let widths = board::widths(width, &folded);
    let mut x = 0.0;
    let lanes: Vec<Lane<'a>> = drawn
        .iter()
        .zip(folded)
        .zip(widths)
        .map(|((d, folded), width)| {
            let lane = Lane {
                column: d.column,
                folded,
                x,
                width,
                grow: d.grow,
                closing: d.closing,
            };
            x += lane.now() + 1.0;
            lane
        })
        .collect();
    // The board keeps its full width while columns grow inside it, so the
    // map above it does not jump.
    (lanes, width)
}

/// A column's content as it comes, goes or moves: clipped to what has grown,
/// faded in, and `slide` pixels away from its place. The wrapping is the same
/// when nothing moves, so the cards keep their scroll position.
pub(super) fn frame<'a>(app: &App, content: El<'a>, lane: &Lane<'_>, slide: f32) -> El<'a> {
    let growing = lane.grow < 1.0;
    let alpha = 1.0 - lane.grow;
    let cover = container(Space::new().width(Fill).height(Fill)).style(move |_| container::Style {
        background: Some(iced::Background::Color(PANEL.scale_alpha(alpha))),
        ..container::Style::default()
    });
    let mut clipped = container(stack![content, cover]).height(Fill).clip(growing);
    if growing {
        clipped = clipped.width(z(lane.now()));
    }
    // Floating things are drawn above everything, so a popup stops them.
    let covered = app.popup().is_some() || app.agent_popup().is_some();
    let slide = if slide.abs() < 0.5 || covered {
        0.0
    } else {
        slide
    };
    float(clipped)
        .translate(move |_, _| iced::Vector::new(slide, 0.0))
        .into()
}

/// How far each column is from its place after a reorder, in screen pixels.
pub(super) fn slides(app: &App, lanes: &[Lane<'_>]) -> Vec<f32> {
    let pi = app.state.current.unwrap_or_default();
    let rooms: Vec<(u64, f32)> = lanes
        .iter()
        .map(|l| (l.column.id, z(l.now()) + 1.0))
        .collect();
    app.motion.slides(pi, &rooms, Instant::now())
}

/// A column's title, with its meaning on hover. While it is renamed, the old
/// name fades out and the new one in.
pub(super) fn title<'a>(app: &App, column: &'a BoardColumn, wide: f32, color: Color) -> El<'a> {
    let pi = app.state.current.unwrap_or_default();
    let (name, alpha) = match app.motion.renaming(pi, column.id, Instant::now()) {
        Some((old, t)) if t < 0.5 => (old.to_owned(), 1.0 - 2.0 * t),
        Some((_, t)) => (column.name.clone(), 2.0 * t - 1.0),
        None => (column.name.clone(), 1.0),
    };
    // The dot, the count badge, the buttons and the gaps take about 170 pixels.
    let shown = cut_title(&name, ((wide - 170.0) / 8.0).max(1.0) as usize).into_owned();
    let mut hint = if shown == name {
        column.meaning.clone()
    } else {
        format!("{name}: {}", column.meaning)
    };
    if let Some(project) = app.project()
        && let Some(secs) = crate::column_time::usual(project, column.id)
    {
        hint = format!("{hint}\n{}", words::usual_stay(&crate::metrics::span(secs)));
    }
    let label = text(shown)
        .size(z(text_size::LABEL))
        .font(bold())
        .color(color.scale_alpha(alpha))
        .wrapping(text::Wrapping::None);
    hover(label, hint)
}

/// Like `tip`, for words made on the spot.
fn hover<'a>(control: impl Into<El<'a>>, words: String) -> El<'a> {
    if words.is_empty() {
        return control.into();
    }
    iced::widget::tooltip(
        control,
        container(text(words).size(text_size::CAPTION).color(TEXT))
            .padding(sp::BUTTON_SM)
            .max_width(320)
            .style(panel(CARD, LINE, radius::MD)),
        iced::widget::tooltip::Position::Bottom,
    )
    .gap(sp::S6)
    .into()
}

/// The button in a column's header that collapses it.
pub(super) fn fold_button<'a>(column: u64) -> El<'a> {
    button(center(icon(Icon::Minus, z(icon_size::XS), MUTED)))
        .width(z(22.0))
        .height(z(22.0))
        .padding(0)
        .style(ghost(false))
        .on_press(Message::FoldColumn(column, true))
        .into()
}

/// The name of a collapsed column, written from top to bottom.
struct Sideways {
    name: String,
    zoom: f32,
}

impl canvas::Program<Message> for Sideways {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        frame.translate(iced::Vector::new(bounds.width / 2.0, 4.0 * self.zoom));
        frame.rotate(std::f32::consts::FRAC_PI_2);
        frame.fill_text(canvas::Text {
            content: self.name.clone(),
            position: iced::Point::ORIGIN,
            color: TEXT,
            size: (13.0 * self.zoom).into(),
            font: bold(),
            align_y: iced::alignment::Vertical::Center,
            ..canvas::Text::default()
        });
        vec![frame.into_geometry()]
    }
}

/// A collapsed column: a thin strip with its count and its name. A click
/// opens it.
pub(super) fn strip<'a>(lane: &Lane<'a>, cards: usize, flash: f32) -> El<'a> {
    let column = lane.column;
    let tint = column_color(column.kind);
    let asks = column.kind == crate::model::Kind::NeedsYou && cards > 0;
    let count = container(
        text(cards.to_string())
            .size(z(text_size::CAPTION))
            .font(bold())
            .color(if asks { RED } else { mix(TEXT, tint, 0.5) }),
    )
    .padding([z(sp::HAIR), z(sp::S6)])
    .style(panel(
        tint.scale_alpha(0.12 + 0.3 * flash),
        tint.scale_alpha(0.35 + 0.5 * flash),
        radius::MD,
    ));
    let name = canvas(Sideways {
        name: column.name.clone(),
        zoom: z(1.0),
    })
    .width(Fill)
    .height(Fill);
    let strip = button(
        column![dot(tint), count, name]
            .spacing(z(sp::S8))
            .align_x(Center),
    )
    .width(z(board::STRIP))
    .height(Fill)
    .padding([z(sp::S12), 0.0])
    .style(ghost(false))
    .on_press(Message::FoldColumn(column.id, false));
    hover(strip, format!("{}: {}", column.name, column.meaning))
}

/// Where each column lies on each board, in the pixels of the scrolled area.
/// `origins` is where the first column of each board starts.
pub(super) fn spans(lanes: &[Lane<'_>], origins: &[f32]) -> Vec<Span> {
    origins
        .iter()
        .flat_map(|&origin| {
            lanes.iter().filter(|l| !l.closing).map(move |l| Span {
                id: l.column.id,
                left: origin + z(l.x),
                right: origin + z(l.x + l.width),
            })
        })
        .collect()
}

/// With the map, each repo has a copy of each column, in board order.
/// A visible empty copy must not hide the marker or attract a jump to cards
/// on another board. An empty column can still be visited on any board.
fn targets(
    project: &Project,
    repos: &[usize],
    spans: &[Span],
    map: bool,
    total: &[(u64, usize)],
) -> Vec<Span> {
    if !map || repos.len() <= 1 || spans.is_empty() {
        return spans.to_vec();
    }
    let mut targets = Vec::new();
    for (&repo, board) in repos.iter().zip(spans.chunks(spans.len() / repos.len())) {
        let here = crate::stage::counts(project, &[repo]);
        targets.extend(board.iter().copied().filter(|s| {
            total.contains(&(s.id, 0)) || here.iter().any(|&(id, n)| id == s.id && n > 0)
        }));
    }
    targets
}

/// The board's one summary: a chip for each column with its name and its
/// number of cards, from `stage::counts`, the same number its header shows.
/// The ones in the window are lit; a click jumps to one. After them, what the
/// last scheduled check saw.
fn chips<'a>(
    app: &'a App,
    counts: &[(u64, usize)],
    lanes: &[Lane<'a>],
    spans: &[Span],
    targets: &[Span],
    width: f32,
) -> El<'a> {
    let view = app.board_x();
    let mut row = Row::new().spacing(sp::S6).align_y(Center);
    for lane in lanes.iter().filter(|l| !l.closing) {
        let column = lane.column;
        let mine: Vec<Span> = targets
            .iter()
            .filter(|s| s.id == column.id)
            .copied()
            .collect();
        let seen = mine.iter().any(|&s| board::in_view(s, view, width));
        let count = counts
            .iter()
            .find_map(|&(id, many)| (id == column.id).then_some(many))
            .unwrap_or(0);
        let tint = column_color(column.kind);
        let chip = button(
            row![
                dot(tint),
                text(&column.name)
                    .size(text_size::CAPTION)
                    .wrapping(text::Wrapping::None)
                    .color(if seen { TEXT } else { MUTED }),
                text(count.to_string())
                    .size(text_size::CAPTION)
                    .font(bold())
                    .color(if seen { tint } else { MUTED }),
            ]
            .spacing(sp::S6)
            .align_y(Center),
        )
        .padding(sp::BUTTON_SM)
        .style(nav(seen));
        // The board whose copy of this column is nearest the window.
        let nearest = mine
            .iter()
            .min_by(|a, b| (a.left - view).abs().total_cmp(&(b.left - view).abs()));
        row = row.push(
            chip.on_press_maybe(nearest.map(|&s| Message::JumpTo(board::jump(spans, s, width)))),
        );
    }
    if let Some(line) = app.state.current.and_then(|pi| app.watch.line(pi)) {
        row = row.push(
            container(
                text(line)
                    .size(text_size::CAPTION)
                    .color(MUTED)
                    .wrapping(text::Wrapping::None),
            )
            .padding([0.0, sp::S10]),
        );
    }
    // Keep every count reachable even if the names exceed the window width.
    let summary = scrollable(row)
        .direction(scrollable::Direction::Horizontal(
            scrollable::Scrollbar::new()
                .width(sp::S4)
                .scroller_width(sp::S4)
                .spacing(sp::S4),
        ))
        .width(Fill);
    container(summary)
        .width(Fill)
        .height(SUMMARY_H)
        .padding([0.0, PAD])
        .align_y(Center)
        .clip(true)
        .into()
}

/// A round button at the edge that scrolls towards more columns.
fn arrow<'a>(left: bool, to: f32) -> El<'a> {
    let which = if left { Icon::Back } else { Icon::ChevronRight };
    button(center(icon(which, icon_size::MD, TEXT)))
        .width(34)
        .height(34)
        .padding(0)
        .style(|_, status| button::Style {
            background: Some(iced::Background::Color(mix(
                CARD,
                Color::WHITE,
                if matches!(status, button::Status::Hovered) {
                    0.1
                } else {
                    0.0
                },
            ))),
            border: iced::Border {
                color: LINE,
                width: sp::HAIR,
                radius: radius::ROUND.into(),
            },
            ..button::Style::default()
        })
        .on_press(Message::JumpTo(to))
        .into()
}

/// Around the scrolling boards: the summary chips on top, arrows at the edges
/// that hide columns, and a red marker while the column that waits for the
/// user is out of sight.
pub(super) fn around<'a>(
    app: &'a App,
    project: &'a Project,
    repos: &[usize],
    lanes: &[Lane<'a>],
    spans: Vec<Span>,
    width: f32,
    boards: El<'a>,
) -> El<'a> {
    let view = app.board_x();
    let (left, right) = board::hidden(&spans, view, width);
    app.edges.set((left, right));
    let counts = crate::stage::counts(project, repos);
    let targets = targets(project, repos, &spans, app.state.show_map, &counts);
    let top = chips(app, &counts, lanes, &spans, &targets, width);
    let covered = app.popup().is_some() || app.agent_popup().is_some();
    let wanted: Vec<Span> = targets
        .iter()
        .filter(|s| {
            project
                .column(s.id)
                .is_some_and(|c| c.kind == crate::model::Kind::NeedsYou)
                && !counts.contains(&(s.id, 0))
        })
        .copied()
        .collect();
    let away = board::out_of_view(&wanted, view, width);
    let mut layers = stack![boards];
    if !covered && (left || right) {
        let side = |show: bool, is_left: bool| -> El<'a> {
            if show {
                arrow(is_left, board::page(&spans, view, width, !is_left))
            } else {
                Space::new().width(0).into()
            }
        };
        layers = layers.push(
            container(
                row![side(left, true), space::horizontal(), side(right, false)].align_y(Center),
            )
            .width(Fill)
            .height(Fill)
            .padding([0.0, sp::S6])
            .align_y(Center),
        );
    }
    if let Some((to_left, span)) = away.filter(|_| !covered) {
        let needs = crate::stage::in_column(project, repos, span.id);
        // The name of the column it jumps to, as in its chip.
        let name = project
            .column(span.id)
            .map_or("Your call", |column| column.name.as_str());
        let words = if to_left {
            format!("\u{2190} {name} ({needs})")
        } else {
            format!("{name} ({needs}) \u{2192}")
        };
        let marker = button(text(words).size(text_size::LABEL).font(bold()))
            .padding(sp::BUTTON)
            .style(solid(RED))
            .on_press(Message::JumpTo(board::jump(&spans, span, width)));
        layers = layers.push(
            container(marker)
                .width(Fill)
                .height(Fill)
                .padding(sp::S12)
                .align_x(if to_left {
                    iced::alignment::Horizontal::Left
                } else {
                    iced::alignment::Horizontal::Right
                })
                .align_y(iced::alignment::Vertical::Bottom),
        );
    }
    column![top, layers.width(Fill).height(Fill)]
        .width(Fill)
        .height(Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, default_columns};

    fn lanes(columns: &[BoardColumn]) -> Vec<Lane<'_>> {
        columns
            .iter()
            .enumerate()
            .map(|(at, column)| Lane {
                column,
                folded: false,
                x: at as f32 * 301.0,
                width: 300.0,
                grow: 1.0,
                closing: false,
            })
            .collect()
    }

    /// Two columns for questions, and one card in the second of them.
    fn project() -> Project {
        let mut project = crate::demo::state().projects.remove(0);
        project.columns = default_columns();
        project.columns.push(BoardColumn {
            id: 6,
            name: "Waiting for review".to_owned(),
            ..project.columns[2].clone()
        });
        project.cards.truncate(1);
        let card = &mut project.cards[0];
        card.kind = Kind::NeedsYou;
        card.marks = Default::default();
        card.marks.placed = Some(crate::card_tools::Placed {
            column: 6,
            over: Kind::NeedsYou,
        });
        project
    }

    #[test]
    fn the_marker_points_at_the_column_that_holds_the_cards() {
        let mut project = project();
        let repos = [project.cards[0].repo];
        assert_eq!(crate::stage::in_column(&project, &repos, 6), 1);
        assert_eq!(crate::stage::in_column(&project, &repos, 3), 0);
        assert_eq!(crate::stage::in_column(&project, &[], 6), 0);
        let spans = spans(&lanes(&project.columns), &[0.0, 2000.0]);
        let both = [(repos[0] + 1) % project.repos.len(), repos[0]];
        let counts = crate::stage::counts(&project, &both);
        let found = targets(&project, &both, &spans, true, &counts);
        let copies: Vec<_> = found.iter().filter(|s| s.id == 6).collect();
        assert_eq!(copies.len(), 1);
        assert!(copies[0].left >= 2000.0);
        // Without cards, either copy will do.
        project.cards.clear();
        let counts = crate::stage::counts(&project, &both);
        assert_eq!(targets(&project, &both, &spans, true, &counts), spans);
    }

    #[test]
    fn a_move_counts_once_and_archiving_removes_the_card() {
        let mut project = project();
        let repo = project.cards[0].repo;
        let occupied = |project: &Project| {
            crate::stage::counts(project, &[repo])
                .into_iter()
                .filter(|&(_, n)| n > 0)
                .collect::<Vec<_>>()
        };
        assert_eq!(occupied(&project), [(6, 1)]);
        project.cards[0].marks.placed = None;
        assert_eq!(occupied(&project), [(3, 1)]);
        project.cards[0].merged = true;
        project.cards[0].kind = Kind::Shipped;
        project.cards[0].marks.archived = true;
        assert!(occupied(&project).is_empty());
    }

    #[test]
    fn each_board_has_a_span_for_each_column_that_stays() {
        let columns = default_columns();
        let mut lanes = lanes(&columns[..2]);
        lanes[1].closing = true;
        let spans = spans(&lanes, &[10.0, 1000.0]);
        let found: Vec<(u64, f32, f32)> = spans.iter().map(|s| (s.id, s.left, s.right)).collect();
        assert_eq!(found, [(1, 10.0, 310.0), (1, 1000.0, 1300.0)]);
    }
}
