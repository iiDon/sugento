//! The away digest: one short card at the top of General.

use iced::widget::{Column, button, column, container, row, space, text};
use iced::{Center, Color, Fill};

use super::El;
use crate::Message;
use crate::digest::Mark;
use crate::icons::{Icon, icon};
use crate::model::Project;
use crate::style::{GREEN, LANE, MUTED, ORANGE, RED, TEXT, bold, ghost, mix, panel};

fn look(mark: Mark) -> (Icon, Color) {
    match mark {
        Mark::Done => (Icon::CheckCircle, GREEN),
        Mark::Waiting => (Icon::User, ORANGE),
        Mark::Failed => (Icon::Alert, RED),
        Mark::More => (Icon::Chat, MUTED),
    }
}

/// The card, or nothing: when it is not General, or nothing changed.
pub fn view<'a>(app: &'a crate::App, project: &'a Project, is_chief: bool) -> El<'a> {
    let shown =
        is_chief && !app.state.old_chat && app.open_thread() == crate::model::Thread::General;
    let digest = app
        .digests
        .iter()
        .find(|(key, _)| *key == project.key)
        .map(|(_, digest)| digest);
    let (true, Some(digest)) = (shown, digest) else {
        return space::vertical().height(0).into();
    };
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
        text("While you were away")
            .size(13)
            .font(bold())
            .color(TEXT),
        space::horizontal(),
        button(text("Dismiss").size(12).color(MUTED))
            .padding([3, 9])
            .style(ghost(true))
            .on_press(Message::DismissDigest),
    ]
    .align_y(Center);
    container(
        container(column![head, lines].spacing(7))
            .width(Fill)
            .padding(12)
            .style(panel(mix(LANE, GREEN, 0.05), GREEN.scale_alpha(0.3), 12.0)),
    )
    .padding([8, 14])
    .into()
}
