//! The away digest: one short card at the top of General.

use iced::widget::{Column, button, column, container, row, space, text};
use iced::{Center, Color, Fill};

use super::El;
use crate::Message;
use crate::digest::{Digest, Mark};
use crate::icons::{Icon, icon};
use crate::model::Project;
use crate::style::{BLUE, GREEN, LANE, MUTED, ORANGE, RED, TEXT, bold, ghost, mix, panel};

fn look(mark: Mark) -> (Icon, Color) {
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
        for (title, digest) in [
            ("Progress report", find(&app.reports)),
            ("While you were away", find(&app.digests)),
        ] {
            if let Some(digest) = digest {
                cards = cards.push(card(title, digest));
            }
        }
    }
    cards.into()
}

fn card<'a>(title: &'a str, digest: &Digest) -> El<'a> {
    let lines = Column::with_children(digest.shown().into_iter().map(|line| {
        let (which, color) = look(line.mark);
        let label = text(line.text)
            .size(12)
            .color(TEXT)
            .width(Fill)
            .wrapping(text::Wrapping::WordOrGlyph);
        let one = row![icon(which, 13.0, color), label]
            .spacing(8)
            .align_y(Center);
        match line.card {
            Some(id) => button(one)
                .padding([2, 4])
                .style(ghost(false))
                .width(Fill)
                .on_press(Message::OpenCard(id))
                .into(),
            None => one.into(),
        }
    }))
    .spacing(3);
    let head = row![
        text(title).size(13).font(bold()).color(TEXT),
        space::horizontal(),
        button(text("Dismiss").size(12).color(MUTED))
            .padding([3, 9])
            .style(ghost(true))
            .on_press(Message::DismissDigest),
    ]
    .align_y(Center);
    let summary = text(digest.summary()).size(12).color(MUTED);
    container(
        container(column![head, summary, lines].spacing(7))
            .width(Fill)
            .padding(12)
            .style(panel(mix(LANE, GREEN, 0.05), GREEN.scale_alpha(0.3), 12.0)),
    )
    .padding([8, 14])
    .into()
}
