//! The orchestrator's status report as one compact card in the chat.

use crate::focus::button;
use iced::widget::{Column, column, container, row, space, text};
use iced::{Center, Color, Fill};

use super::{El, byline, copy_button};
use crate::Message;
use crate::icons::{Icon, icon};
use crate::model::Entry;
use crate::status_card::{HEADLINE, Mark, Report, TITLE, short};
use crate::style::{BLUE, GREEN, LANE, MUTED, ORANGE, RED, TEXT, bold, ghost, mix, panel};

fn look(mark: Mark) -> (Icon, Color) {
    match mark {
        Mark::Done => (Icon::CheckCircle, GREEN),
        Mark::Started => (Icon::Clock, BLUE),
        Mark::Blocked => (Icon::Alert, ORANGE),
        Mark::NeedsYou => (Icon::User, RED),
        Mark::Info => (Icon::Chat, MUTED),
    }
}

pub fn view<'a>(
    entry: &'a Entry,
    report: &'a Report,
    speaker: &str,
    open: bool,
    toggle: Message,
) -> El<'a> {
    let asks = report.items.iter().any(|line| line.state == Mark::NeedsYou);
    let tint = if asks { RED } else { GREEN };
    let words = |line: String, size: f32, color: Color| {
        text(line)
            .size(size)
            .color(color)
            .shaping(text::Shaping::Advanced)
            // A word with no spaces breaks at the edge instead of running out.
            .wrapping(text::Wrapping::WordOrGlyph)
    };
    let mut all = column![
        row![
            byline(Icon::Cpu, speaker.to_owned(), GREEN),
            space::horizontal(),
            copy_button(&entry.text),
        ]
        .align_y(Center),
        words(short(&report.headline, HEADLINE).0, 14.0, TEXT)
            .width(Fill)
            .font(bold()),
    ]
    .spacing(7);
    let lines = Column::with_children(report.items.iter().map(|line| {
        let (which, color) = look(line.state);
        let mut one = row![
            icon(which, 13.0, color),
            words(short(&line.title, TITLE).0, 12.0, TEXT).width(Fill),
        ]
        .spacing(8)
        .align_y(Center);
        if !line.link.is_empty() {
            one = one.push(words(line.link.clone(), 12.0, MUTED));
        }
        one.into()
    }))
    .spacing(5);
    all = all.push(lines);
    let details = report.details();
    if !details.is_empty() {
        let label = if open { "Hide details" } else { "Details" };
        all = all.push(
            button(text(label).size(12))
                .padding([3, 9])
                .style(ghost(true))
                .on_press(toggle),
        );
        if open {
            all = all.push(words(details.join("\n"), 12.0, MUTED));
        }
    }
    container(all)
        .width(Fill)
        .padding(12)
        .style(panel(mix(LANE, tint, 0.05), tint.scale_alpha(0.3), 12.0))
        .into()
}
