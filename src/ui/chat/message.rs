//! One message of the new chat: who said it to whom and when, what it answers,
//! and its words.

use crate::focus::button;
use chrono::{DateTime, Local, TimeZone};
use iced::widget::{Column, Space, column, container, image, row, text, tooltip};
use iced::{Center, Color, Fill, Font, Padding, Shrink};

use super::Event;
use super::hover::{self, Side};
use super::markdown;
use super::row::{Kind, Party, Quote, Row};
use super::text::{Ink, Texts};
use super::window::Key;
use crate::Message;
use crate::chatlog;
use crate::icons::{Icon, icon, provider_mark};
use crate::model::{Project, Who};
use crate::paste;
use crate::style::{
    BLUE, CARD, GREEN, LANE, LINE, LINE_SOFT, MUTED, ORANGE, TEXT, VIOLET, alpha, bold, chat_size,
    ghost, icon_size, mark, mix, note_box, panel, radius, semibold, sp, text_size,
};
use crate::ui::{El, action_chips, chip_label, tip, tool_color, undo_button, words_width};
use crate::words;

/// The widest a message gets, so that lines stay easy to read.
const WIDEST: f32 = crate::layout::CHAT_MAX;
/// The room beside mail, on the side it did not come from.
const ASIDE: f32 = sp::S28;
/// How much of a message its quote shows, in characters.
const QUOTED: usize = 120;

/// An agent's address or the user, as a person reads it.
pub fn name(party: Party) -> String {
    match party {
        Party::User => words::YOU.to_owned(),
        Party::App => words::APP_NAME.to_owned(),
        Party::Agent(address) => words::speaker(address),
    }
}

/// A time as the chat shows it: the clock today, with the date before that.
fn stamp<T: TimeZone>(at: &DateTime<T>, now: &DateTime<T>) -> String
where
    T::Offset: std::fmt::Display,
{
    let format = if at.date_naive() == now.date_naive() {
        "%H:%M"
    } else if at.format("%Y").to_string() == now.format("%Y").to_string() {
        "%-d %b %H:%M"
    } else {
        "%-d %b %Y %H:%M"
    };
    at.format(format).to_string()
}

/// The short and the exact time; none when it was never saved.
fn times(at: u64) -> Option<(String, String)> {
    let seconds = i64::try_from(at).ok().filter(|&at| at > 0)?;
    let at = DateTime::from_timestamp(seconds, 0)?.with_timezone(&Local);
    let exact = at.format("%a %-d %b %Y, %H:%M:%S").to_string();
    Some((stamp(&at, &Local::now()), exact))
}

fn time<'a>(at: u64) -> Option<El<'a>> {
    let (short, exact) = times(at)?;
    let label = container(text(exact).size(text_size::CAPTION).color(TEXT))
        .padding(sp::BUTTON_SM)
        .style(panel(CARD, LINE, radius::SM));
    Some(
        tooltip(
            text(short).size(text_size::CAPTION).color(MUTED),
            label,
            tooltip::Position::Top,
        )
        .into(),
    )
}

/// The exact time of a message that has no header of its own (it is stacked
/// under the one above), for its action bar: shown on hover and on Tab.
fn bar_time<'a>(stacked: bool, at: u64) -> Option<El<'a>> {
    let (_, exact) = times(at).filter(|_| stacked)?;
    Some(
        container(text(exact).size(text_size::CAPTION).color(MUTED))
            .padding(sp::CHIP)
            .into(),
    )
}

/// The things after Copy in an action bar, side by side; none when empty.
fn after_copy<'a>(items: impl IntoIterator<Item = El<'a>>) -> Option<El<'a>> {
    let items: Vec<El<'a>> = items.into_iter().collect();
    (!items.is_empty()).then(|| {
        iced::widget::Row::with_children(items)
            .spacing(sp::S2)
            .align_y(Center)
            .into()
    })
}

/// The model an agent runs on, small and quiet: its tool's initial and the
/// short name. The full name is on hover.
fn model<'a>(project: &Project, party: Party) -> Option<El<'a>> {
    let Party::Agent(address) = party else {
        return None;
    };
    let spec = &project.agents.iter().find(|a| a.name == address)?.spec;
    let chip = row![
        provider_mark(spec.provider, text_size::CAPTION * mark::CHIP),
        text(chip_label(spec))
            .size(text_size::CAPTION)
            .color(MUTED)
            .wrapping(text::Wrapping::None),
    ]
    .spacing(sp::S4)
    .align_y(Center);
    Some(tip(chip, words::full_model(spec)))
}

fn color(project: &Project, party: Party) -> Color {
    match party {
        Party::User => VIOLET,
        Party::App => ORANGE,
        Party::Agent(address) => tool_color(project.agents.iter().find(|a| a.name == address)),
    }
}

/// The small square with the sender's sign.
fn avatar<'a>(project: &Project, party: Party) -> El<'a> {
    let tint = color(project, party);
    let which = match party {
        Party::User => Icon::User,
        Party::App => Icon::Alert,
        Party::Agent(_) => Icon::Cpu,
    };
    container(icon(which, icon_size::XS, tint))
        .center_x(sp::S20)
        .center_y(sp::S20)
        .style(panel(
            tint.scale_alpha(alpha::TINT),
            tint.scale_alpha(alpha::EDGE),
            radius::SM,
        ))
        .into()
}

/// The quiet line over a group of messages: "Orchestrator  [model]  14:32".
/// Name the recipient on mail and in card threads, where the user might
/// otherwise mistake the orchestrator for the card's worker.
fn header<'a>(project: &Project, said: &Row) -> El<'a> {
    let user = said.sender == Party::User;
    let mut head = iced::widget::Row::new().spacing(sp::S6).align_y(Center);
    if !user {
        head = head.push(avatar(project, said.sender));
    }
    head = head.push(
        text(name(said.sender))
            .size(text_size::CAPTION)
            .font(semibold())
            .color(TEXT),
    );
    if let Some(model) = model(project, said.sender) {
        head = head.push(model);
    }
    if said.kind == Kind::Mail || (user && said.thread != crate::model::Thread::General) {
        head = head.push(
            text(words::recipient(&name(said.receiver)))
                .size(text_size::CAPTION)
                .color(MUTED)
                .shaping(text::Shaping::Advanced),
        );
    }
    if let Some(time) = time(said.at) {
        head = head.push(time);
    }
    head.wrap().into()
}

/// How a message is set in the chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    /// The user's words, in a bubble on the right.
    Bubble,
    /// The chat agent's own answer: plain words on the chat, no box.
    Answer,
    /// Mail between agents (a report, a task): a compact tinted card, set
    /// to the side it came from. `mine` is mail the chat's agent sent.
    Card { mine: bool },
}

/// How a row is set: answers lie on the chat, reports from other agents
/// are cards, so the two never look alike.
pub fn frame(kind: Kind, sender: Party, mine: bool) -> Frame {
    match (kind, sender) {
        (Kind::Mail, _) => Frame::Card { mine },
        (_, Party::User) => Frame::Bubble,
        _ => Frame::Answer,
    }
}

/// The first words of a message, on one line and without markdown signs.
pub fn excerpt(words: &str) -> String {
    let mut line = String::new();
    // Fences and heading marks say nothing; "#118" does.
    let marks = |word: &str| word == "```" || word.chars().all(|c| c == '#');
    for word in words.split_whitespace().filter(|word| !marks(word)) {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        if line.chars().count() > QUOTED {
            break;
        }
    }
    let line = markdown::inline(&line).words;
    match line.char_indices().nth(QUOTED) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

/// The strip over a reply with what it answers. A click goes to the original,
/// when this chat shows it.
fn quoted<'a>(project: &Project, quote: &Quote, target: Option<Key>, fill: bool) -> El<'a> {
    let width = if fill { Fill } else { Shrink };
    let mut said = Column::new().spacing(sp::S2).width(width);
    if let Quote::Message { from, at, .. } = quote {
        let mut head = row![
            text(name(*from))
                .size(text_size::CAPTION)
                .font(bold())
                .color(color(project, *from))
        ]
        .spacing(sp::S6);
        if let Some((short, _)) = times(*at) {
            head = head.push(text(short).size(text_size::CAPTION).color(MUTED));
        }
        said = said.push(head);
    }
    said = said.push(
        text(excerpt(quote.words()))
            .size(text_size::CAPTION)
            .color(MUTED)
            .shaping(text::Shaping::Advanced),
    );
    let bar = bar();
    button(row![bar, said].spacing(sp::S8).height(Shrink))
        .width(width)
        .padding([sp::S4, sp::S8])
        .style(ghost(true))
        .on_press_maybe(target.map(|key| Message::Chat(Event::Jump(key))))
        .into()
}

/// The blue bar at the side of a quote.
pub fn bar<'a>() -> El<'a> {
    container(Space::new().width(chat_size::QUOTE_BAR).height(Fill))
        .style(panel(
            BLUE.scale_alpha(alpha::BAR),
            Color::TRANSPARENT,
            radius::XS,
        ))
        .into()
}

/// The action bar of a message: Quote and Copy, and `extra` after them.
/// With part of the words `picked` (selected), Quote takes only that part.
/// Without words there is only `extra`. It shows on hover or Tab (`hover`).
pub(super) fn actions_bar<'a>(words: &str, picked: Option<&str>, extra: Option<El<'a>>) -> El<'a> {
    let mut line = iced::widget::Row::new().spacing(sp::S2).align_y(Center);
    if !words.is_empty() {
        let (label, quote) = match picked {
            Some(picked) => (words::QUOTE_SELECTION, picked),
            None => (words::QUOTE, words),
        };
        line = line
            .push(
                button(text(label).size(text_size::CAPTION).color(MUTED))
                    .padding(sp::CHIP)
                    .style(ghost(false))
                    .on_press(Message::QuoteWords(quote.to_owned())),
            )
            .push(
                button(
                    row![
                        icon(Icon::Copy, icon_size::XS, MUTED),
                        text(words::COPY).size(text_size::CAPTION).color(MUTED),
                    ]
                    .spacing(sp::S4)
                    .align_y(Center),
                )
                .padding(sp::CHIP)
                .style(ghost(false))
                .on_press(Message::Copy(words.to_owned())),
            );
    }
    container(line.extend(extra).wrap())
        .padding(sp::S2)
        .style(panel(CARD, LINE, radius::MD))
        .into()
}

/// A message with its action bar on hover; with nothing to act on, alone.
fn with_actions<'a>(
    content: impl Into<El<'a>>,
    words: &str,
    picked: Option<&str>,
    extra: Option<El<'a>>,
    side: Side,
) -> El<'a> {
    if words.is_empty() && extra.is_none() {
        return content.into();
    }
    hover::actions(content, actions_bar(words, picked, extra), side)
}

/// The quote inside a message the user sent: a bar and the start of the words.
fn sent_strip<'a>(words: &str) -> El<'a> {
    let bar = bar();
    row![
        bar,
        text(excerpt(words))
            .size(text_size::CAPTION)
            .color(MUTED)
            .shaping(text::Shaping::Advanced)
    ]
    .spacing(sp::S8)
    .height(iced::Shrink)
    .into()
}

/// The sent images as small pictures; a click opens the file. After a restart
/// there is no small copy, so a plain chip stands in.
fn thumbnails<'a>(paths: &[&str], thumbs: &paste::Thumbs) -> El<'a> {
    let items = paths.iter().enumerate().map(|(index, path)| {
        // Sent before a restart: read the small picture back from the file.
        let thumb = thumbs
            .borrow_mut()
            .entry((*path).to_owned())
            .or_insert_with(|| {
                let folder = crate::store::folder()?.join("images");
                paste::thumb_from_file(std::path::Path::new(path), &folder)
            })
            .clone();
        let face: El<'a> = match thumb {
            Some(thumb) => image(thumb)
                .width(chat_size::THUMBNAIL)
                .height(chat_size::THUMBNAIL)
                .into(),
            None => text(words::image_number(index + 1))
                .size(text_size::CAPTION)
                .color(TEXT)
                .into(),
        };
        button(face)
            .padding(sp::S4)
            .style(ghost(false))
            .on_press(Message::OpenImage((*path).to_owned()))
            .into()
    });
    iced::widget::Row::with_children(items)
        .spacing(sp::S6)
        .wrap()
        .into()
}

/// What a message is drawn from, beside its row.
pub struct Look<'a, 'p> {
    pub project: &'p Project,
    pub texts: &'a Texts,
    /// Small pictures of sent images, by path.
    pub thumbs: &'a paste::Thumbs,
    /// It follows another from the same sender: no header.
    pub stacked: bool,
    /// What it answers, and where a click on that goes.
    pub quote: Option<(Quote<'a>, Option<Key>)>,
    /// Its long words are unfolded.
    pub open: bool,
    pub toggle: Message,
    /// The user's messages offer "Move to card...": the orchestrator's chat.
    pub movable: bool,
    /// Retry on the agent's last answer.
    pub retry: Retry,
    /// What Edit sends, on the user's last message only (#18).
    pub edit: Option<Message>,
    /// Set on an answer a retry set aside: whether it is open, and what
    /// opens or folds it.
    pub earlier: Option<(bool, Message)>,
}

/// Retry on an answer (#34).
#[derive(Clone, Debug)]
pub enum Retry {
    /// Not the last answer: no button.
    None,
    /// What a press sends.
    Ready(Message),
    /// The agent is at work: the button is off and says why.
    Busy,
}

/// The Retry button of the action bar.
fn retry_button<'a>(retry: &Retry) -> Option<El<'a>> {
    let face = || {
        row![
            icon(Icon::Refresh, icon_size::XS, MUTED),
            text(words::RETRY_ANSWER)
                .size(text_size::CAPTION)
                .color(MUTED),
        ]
        .spacing(sp::S4)
        .align_y(Center)
    };
    let make = |press: Option<Message>| {
        button(face())
            .padding(sp::CHIP)
            .style(ghost(false))
            .on_press_maybe(press)
    };
    match retry {
        Retry::None => None,
        Retry::Ready(press) => Some(make(Some(press.clone())).into()),
        Retry::Busy => Some(tip(make(None), words::RETRY_BUSY)),
    }
}

/// The folded row of an answer a retry set aside: "Earlier answer" and its
/// first words. A click opens it.
fn earlier<'a>(words: &str, open: bool, toggle: Message) -> El<'a> {
    let arrow = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let head = button(
        row![
            icon(arrow, icon_size::SM, MUTED),
            text(words::EARLIER_ANSWER)
                .size(text_size::CAPTION)
                .font(semibold())
                .color(MUTED),
            container(
                text(excerpt(words))
                    .size(text_size::CAPTION)
                    .color(MUTED)
                    .wrapping(text::Wrapping::None)
                    .shaping(text::Shaping::Advanced),
            )
            .width(Fill)
            .clip(true),
        ]
        .spacing(sp::S8)
        .align_y(Center),
    )
    .width(Fill)
    .padding([sp::S6, sp::S10])
    .style(ghost(true))
    .on_press(toggle);
    container(head).max_width(WIDEST).into()
}

/// Shows a message's action bar at all times, for screenshots: the demo's
/// `--retry` and `--edit` (hover cannot be faked there).
fn pinned(flag: &str) -> bool {
    static PINNED: std::sync::OnceLock<[bool; 2]> = std::sync::OnceLock::new();
    let pinned = PINNED.get_or_init(|| {
        let has = |flag: &str| std::env::args().any(|arg| arg == flag);
        [
            has("--demo") && has("--retry"),
            has("--demo") && has("--edit"),
        ]
    });
    pinned[usize::from(flag == "--edit")]
}

/// The Edit button of the user's last message: it puts the message back in
/// the box.
fn edit_button<'a>(press: Message) -> El<'a> {
    button(
        text(words::EDIT_MESSAGE)
            .size(text_size::CAPTION)
            .color(MUTED),
    )
    .padding(sp::CHIP)
    .style(ghost(false))
    .on_press(press)
    .into()
}

/// The small button that starts moving a message to a card's thread.
fn move_button<'a>(entry: &crate::model::Entry) -> El<'a> {
    button(
        text(words::MOVE_TO_CARD)
            .size(text_size::CAPTION)
            .color(MUTED),
    )
    .padding(sp::CHIP)
    .style(ghost(false))
    .on_press(Message::MovePick(Some(entry.id)))
    .into()
}

/// The quiet line that says the talk went on in a card's thread; a click
/// opens it.
pub fn continued<'a>(entry: &crate::model::Entry) -> El<'a> {
    let thread = entry
        .moved_to
        .map_or(crate::model::Thread::General, crate::model::Thread::Card);
    button(
        text(entry.text.clone())
            .size(text_size::CAPTION)
            .color(BLUE),
    )
    .padding([sp::S4, sp::S6])
    .style(ghost(false))
    .on_press(Message::OpenThread(thread))
    .into()
}

/// A message between the user and an agent, or between agents. `mine` is set
/// for what the chat's agent said.
pub fn view<'a>(mut look: Look<'a, '_>, said: &Row<'a>, mine: bool) -> El<'a> {
    let Some(entry) = said.entry else {
        return Space::new().into();
    };
    // An answer set aside by a retry: one quiet row, the whole answer under
    // it when opened.
    if let Some((open, toggle)) = look.earlier.take() {
        let head = earlier(&entry.text, open, toggle);
        if !open {
            return head;
        }
        return column![head, view(look, said, mine)].spacing(sp::S6).into();
    }
    let from_user = entry.who == Who::User && said.sender == Party::User;
    // The agent gets "Attached image: path" lines; the user sees thumbnails.
    let (words, pictures) = if from_user {
        paste::split_attached(&entry.text)
    } else {
        (entry.text.as_str(), Vec::new())
    };
    // The quote the user sent comes off the words and shows as a bar.
    let (sent_quote, words) = if from_user {
        crate::quote::split_quote(words)
    } else {
        (None, words)
    };
    // Only the visible editor can supply a selection. A collapsed message
    // must not quote a hidden selection from the expanded version.
    let cut = if from_user { None } else { chatlog::cut(words) };
    let shown = if look.open {
        words
    } else {
        cut.unwrap_or(words)
    };
    let key = super::text::key(said.id, from_user, shown);
    let picked = look.texts.selected(key);
    if from_user {
        return bubble(
            &look,
            said,
            entry,
            words,
            picked,
            sent_quote.as_deref(),
            &pictures,
        );
    }
    let mut all = Column::new().spacing(sp::S6);
    if !look.stacked {
        all = all.push(header(look.project, said));
    }
    if let Some((quote, target)) = &look.quote {
        all = all.push(quoted(look.project, quote, *target, true));
    }
    let card = frame(said.kind, said.sender, mine);
    let side = if look.stacked {
        Side::Beside
    } else {
        Side::Over
    };
    if !words.is_empty() {
        // Mail is set a little smaller, so a report reads as a note beside
        // the answer and not as one.
        let ink = match card {
            Frame::Card { .. } => Ink {
                line_height: chat_size::REPORT_LINE,
                ..Ink::default()
            },
            _ => Ink::default(),
        };
        let body = look.texts.show(key, shown, ink);
        all = all.push(if cut.is_some() {
            let label = if look.open {
                words::FEWER
            } else {
                words::SHOW_MORE
            };
            let more = button(text(label).size(text_size::CAPTION).color(BLUE))
                .padding(sp::CHIP)
                .style(ghost(false))
                .on_press(look.toggle);
            column![body, more].spacing(sp::S6).into()
        } else {
            body
        });
    }
    if !entry.chips.is_empty() {
        all = all.push(action_chips(&entry.chips));
    }
    let Frame::Card { mine } = card else {
        // The agent's own replies lie on the chat itself.
        let answer = all.max_width(WIDEST).width(Fill);
        let retry = retry_button(&look.retry);
        let pin = retry.is_some() && pinned("--retry");
        // Retry first (a button), then the time of a stacked message.
        let more = after_copy(retry.into_iter().chain(bar_time(look.stacked, said.at)));
        if pin {
            return hover::pinned(answer, actions_bar(words, picked, more), side);
        }
        return with_actions(answer, words, picked, more, side);
    };
    // Mail is a compact card, tinted and set to the side it came from.
    let tint = if mine { GREEN } else { BLUE };
    let card = container(all)
        .width(Fill)
        .max_width(WIDEST)
        .padding([sp::S8, sp::S12])
        .style(note_box(tint));
    let when = after_copy(bar_time(look.stacked, said.at));
    let card = with_actions(card, words, picked, when, side);
    let aside = if mine {
        Padding::ZERO.left(ASIDE)
    } else {
        Padding::ZERO.right(ASIDE)
    };
    let side = container(card).width(Fill).padding(aside);
    if mine {
        side.align_right(Fill).into()
    } else {
        side.into()
    }
}

/// The user's message: a bubble on the right with its header, quote and
/// pictures over it. Its action bar shows on its left.
fn bubble<'a>(
    look: &Look<'a, '_>,
    said: &Row<'a>,
    entry: &crate::model::Entry,
    words: &'a str,
    picked: Option<&str>,
    sent_quote: Option<&str>,
    pictures: &[&str],
) -> El<'a> {
    // Nothing in here may fill the width: the bar sits just left of the
    // widest part, not at the far side of the chat.
    let mut all = Column::new().spacing(sp::S6).align_x(iced::Alignment::End);
    if !look.stacked {
        all = all.push(header(look.project, said));
    }
    if let Some((quote, target)) = &look.quote {
        all = all.push(quoted(look.project, quote, *target, false));
    }
    if let Some(sent) = sent_quote {
        all = all.push(sent_strip(sent));
    }
    if !pictures.is_empty() {
        all = all.push(thumbnails(pictures, look.thumbs));
    }
    if !words.is_empty() {
        let key = super::text::key(said.id, true, words);
        // An editor alone is as wide as it may be, so the bubble is told the
        // width of its words.
        let width = words_width(
            words,
            text_size::LABEL,
            Font::DEFAULT,
            chat_size::BUBBLE_TEXT,
        );
        let ink = Ink {
            line_height: chat_size::BUBBLE_LINE,
            ..Ink::default()
        };
        all = all.push(
            container(container(look.texts.show(key, words, ink)).width(width))
                .padding([sp::S8, sp::S12])
                .style(panel(
                    mix(CARD, VIOLET, alpha::FILL),
                    VIOLET.scale_alpha(alpha::STRONG),
                    radius::XL,
                )),
        );
    }
    let movable = look.movable && entry.thread == crate::model::Thread::General;
    // Edit first, then Move to card, then the time of a stacked message.
    let extra = after_copy(
        look.edit
            .clone()
            .map(edit_button)
            .into_iter()
            .chain(movable.then(|| move_button(entry)))
            .chain(bar_time(look.stacked, said.at)),
    );
    let side = Side::Before {
        stacked: look.stacked,
    };
    // `--edit` pins the bar of the last message open, for screenshots.
    let message = if look.edit.is_some() && pinned("--edit") {
        hover::pinned(all, actions_bar(words, picked, extra), side)
    } else {
        with_actions(all, words, picked, extra, side)
    };
    container(message).width(Fill).align_right(Fill).into()
}

/// A note of the app: a compact card in the middle, so it never reads as
/// anyone's answer. Copy shows on hover; Undo stays, as it is the point.
pub fn note<'a>(texts: &'a Texts, said: &Row<'a>) -> El<'a> {
    let Some(entry) = said.entry else {
        return Space::new().into();
    };
    let ink = Ink {
        size: text_size::CAPTION,
        color: MUTED,
        ..Ink::default()
    };
    // The room the buttons beside it leave.
    let width = words_width(
        &entry.text,
        text_size::CAPTION,
        Font::DEFAULT,
        chat_size::NOTE_TEXT,
    );
    let key = super::text::key(said.id, false, &entry.text);
    let mut line = row![
        icon(Icon::Alert, icon_size::XS, ORANGE),
        container(texts.show(key, &entry.text, ink)).width(width),
    ]
    .spacing(sp::S8)
    .align_y(Center)
    .extend(undo_button(entry));
    if let Some(time) = time(said.at) {
        line = line.push(time);
    }
    let card =
        container(line.wrap())
            .padding(sp::BUTTON_SM)
            .style(panel(LANE, LINE_SOFT, radius::MD));
    let picked = texts.selected(key);
    container(with_actions(card, &entry.text, picked, None, Side::After))
        .center_x(Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn names_and_times_read_plainly() {
        assert_eq!(name(Party::Agent("chief")), "Orchestrator");
        assert_eq!(name(Party::Agent("lead:desktop")), "Team lead · desktop");
        assert_eq!(name(Party::Agent("worker:15")), "Worker 15");
        let at = |s| Utc.timestamp_opt(s, 0).unwrap();
        // 11 Dec 2026, 14:32 and some earlier moments.
        let now = at(1_797_000_000);
        assert_eq!(stamp(&now, &now), now.format("%H:%M").to_string());
        let day = at(1_797_000_000 - 86_400);
        assert_eq!(stamp(&day, &now), day.format("%-d %b %H:%M").to_string());
        let year = at(1_797_000_000 - 400 * 86_400);
        assert!(stamp(&year, &now).contains("2025"));
        assert_eq!(times(0), None);
    }

    #[test]
    fn a_stacked_message_has_its_exact_time_in_its_action_bar() {
        // Under another message's header it has no time of its own.
        assert!(bar_time(true, 1_797_000_000).is_some());
        // With a header of its own the time is there already.
        assert!(bar_time(false, 1_797_000_000).is_none());
        // Never saved: nothing to show.
        assert!(bar_time(true, 0).is_none());
        let (_, exact) = times(1_797_000_000).unwrap();
        assert!(exact.contains(':'), "{exact}");
        assert_eq!(exact.matches(':').count(), 2, "seconds are shown: {exact}");
    }

    #[test]
    fn answers_lie_on_the_chat_and_mail_is_a_card() {
        let chief = Party::Agent("chief");
        let lead = Party::Agent("lead:api");
        assert_eq!(frame(Kind::Message, chief, true), Frame::Answer);
        assert_eq!(frame(Kind::Message, Party::User, false), Frame::Bubble);
        assert_eq!(frame(Kind::Mail, lead, false), Frame::Card { mine: false });
        assert_eq!(frame(Kind::Mail, chief, true), Frame::Card { mine: true });
        // A report is never set like an answer, whoever sent it.
        for sender in [chief, lead, Party::App] {
            for mine in [false, true] {
                assert_ne!(frame(Kind::Mail, sender, mine), Frame::Answer);
            }
        }
    }

    #[test]
    fn a_quote_is_the_start_of_the_message_on_one_line() {
        assert_eq!(excerpt("## Done\n\n**all** `good`"), "Done all good");
        assert_eq!(excerpt("The PR is open: #118."), "The PR is open: #118.");
        let long = excerpt(&"word ".repeat(100));
        assert_eq!(long.chars().count(), QUOTED);
        assert!(long.ends_with('…'));
    }
}
