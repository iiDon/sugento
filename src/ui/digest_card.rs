//! The away digest: one short card at the top of General.

use iced::widget::{Column, button, column, container, row, space, text};
use iced::{Center, Color, Fill};

use super::El;
use crate::Message;
use crate::digest::{Digest, Mark};
use crate::icons::{Icon, icon};
use crate::model::Project;
use crate::style::alpha;
use crate::style::{
    BLUE, GREEN, LANE, MUTED, ORANGE, RED, TEXT, bold, ghost, icon_size, mix, panel, radius, sp,
    text_size,
};

/// The icon and colour of a line, also used by the status strip.
pub(super) fn look(mark: Mark) -> (Icon, Color) {
    match mark {
        Mark::Done => (Icon::CheckCircle, GREEN),
        Mark::Waiting => (Icon::User, ORANGE),
        Mark::Failed => (Icon::Alert, RED),
        Mark::Moving => (Icon::Play, BLUE),
        Mark::More => (Icon::Chat, MUTED),
    }
}

/// The cards, or nothing: when it is not General, or nothing changed. The
/// progress report comes first, then the away digest.
pub fn view<'a>(app: &'a crate::App, project: &'a Project, is_chief: bool) -> El<'a> {
    let shown =
        is_chief && !app.state.old_chat && app.open_thread() == crate::model::Thread::General;
    let find = |list: &'a [(u64, Digest)]| {
        list.iter()
            .find(|(key, _)| *key == project.key)
            .map(|(_, digest)| digest)
    };
    let mut cards = Column::new();
    if shown {
        for (title, digest, report) in [
            ("Progress report", find(&app.reports), true),
            ("While you were away", find(&app.digests), false),
        ] {
            if let Some(digest) = digest {
                cards = cards.push(card(title, digest, report));
            }
        }
    }
    cards.into()
}

fn card<'a>(title: &'a str, digest: &Digest, report: bool) -> El<'a> {
    let now = crate::model::now();
    let lines = Column::with_children(digest.shown().into_iter().map(|line| {
        let (which, color) = look(line.mark);
        let label = text(if report { line.label(now) } else { line.text })
            .size(text_size::CAPTION)
            .color(TEXT)
            .width(Fill)
            .wrapping(text::Wrapping::WordOrGlyph);
        let one = row![icon(which, icon_size::SM, color), label]
            .spacing(sp::S8)
            .align_y(Center);
        let open = line
            .thread
            .map(Message::OpenThread)
            .or_else(|| line.card.map(Message::OpenCard));
        match open {
            Some(message) => button(one)
                .padding([sp::S2, sp::S4])
                .style(ghost(false))
                .width(Fill)
                .on_press(message)
                .into(),
            None => one.into(),
        }
    }))
    .spacing(sp::S4);
    let head = row![
        text(title).size(text_size::LABEL).font(bold()).color(TEXT),
        space::horizontal(),
        button(text("Dismiss").size(text_size::CAPTION).color(MUTED))
            .padding(sp::BUTTON_SM)
            .style(ghost(true))
            .on_press(Message::DismissDigest),
    ]
    .align_y(Center);
    let summary = text(digest.summary()).size(text_size::CAPTION).color(MUTED);
    container(
        container(column![head, summary, lines].spacing(sp::S8))
            .width(Fill)
            .padding(sp::S12)
            .style(panel(
                mix(LANE, GREEN, 0.05),
                GREEN.scale_alpha(alpha::EDGE),
                radius::LG,
            )),
    )
    .padding(sp::BUTTON)
    .into()
}
