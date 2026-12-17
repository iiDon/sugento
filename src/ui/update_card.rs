//! The orchestrator's status report as one compact card in the chat.

use crate::focus::button;
use iced::widget::{Column, column, container, row, space, text};
use iced::{Center, Color, Fill};

use super::{El, byline, copy_button};
use crate::Message;
use crate::icons::{Icon, icon};
use crate::model::Entry;
use crate::status_card::{HEADLINE, Mark, Report, TITLE, short};
use crate::style::{
    BLUE, GREEN, MUTED, ORANGE, RED, TEXT, bold, ghost, icon_size, note_box, sp, text_size,
};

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
    // The old chat shows Copy on the card; the new one on hover.
    copy: bool,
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
        ]
        .extend(copy.then(|| copy_button(&entry.text)))
        .align_y(Center),
        words(short(&report.headline, HEADLINE).0, text_size::BODY, TEXT)
            .width(Fill)
            .font(bold()),
    ]
    .spacing(sp::S8);
    let lines = Column::with_children(report.items.iter().map(|line| {
        let (which, color) = look(line.state);
        let mut one = row![
            icon(which, icon_size::SM, color),
            words(short(&line.title, TITLE).0, text_size::CAPTION, TEXT).width(Fill),
        ]
        .spacing(sp::S8)
        .align_y(Center);
        if !line.link.is_empty() {
            one = one.push(words(line.link.clone(), text_size::CAPTION, MUTED));
        }
        one.into()
    }))
    .spacing(sp::S6);
    all = all.push(lines);
    let details = report.details();
    if !details.is_empty() {
        let label = if open { "Hide details" } else { "Details" };
        all = all.push(
            button(text(label).size(text_size::CAPTION))
                .padding(sp::BUTTON_SM)
                .style(ghost(true))
                .on_press(toggle),
        );
        if open {
            all = all.push(words(details.join("\n"), text_size::CAPTION, MUTED));
        }
    }
    container(all)
        .width(Fill)
        .padding(sp::S12)
        .style(note_box(tint))
        .into()
}
