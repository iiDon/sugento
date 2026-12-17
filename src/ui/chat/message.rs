//! One message of the new chat: who said it to whom and when, what it answers,
//! and its words.

use crate::focus::button;
use chrono::{DateTime, Local, TimeZone};
use iced::widget::{Column, Space, column, container, image, row, space, text, tooltip};
use iced::{Center, Color, Fill, Font, Padding};

use super::Event;
use super::markdown;
use super::row::{Kind, Party, Quote, Row};
use super::text::{Ink, Texts};
use super::window::Key;
use crate::Message;
use crate::chatlog;
use crate::icons::{Icon, icon};
use crate::model::{Project, Who};
use crate::paste;
use crate::style::{
    BLUE, CARD, GREEN, LANE, LINE, MUTED, ORANGE, TEXT, VIOLET, bold, ghost, mix, panel,
};
use crate::ui::{El, action_chips, copy_button, tool_color, undo_button, words_width};

/// The widest a message gets, so that lines stay easy to read.
const WIDEST: f32 = 720.0;
/// The room beside mail, on the side it did not come from.
const ASIDE: f32 = 28.0;
/// How much of a message its quote shows, in characters.
const QUOTED: usize = 120;

/// An agent's address or the user, as a person reads it.
pub fn name(party: Party) -> String {
    match party {
        Party::User => "You".to_owned(),
        Party::App => "Sugento".to_owned(),
        Party::Agent(address) => crate::words::speaker(address),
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
    let label = container(text(exact).size(12).color(TEXT))
        .padding([5, 9])
        .style(panel(CARD, LINE, 6.0));
    Some(
        tooltip(
            text(short).size(11).color(MUTED),
            label,
            tooltip::Position::Top,
        )
        .into(),
    )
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
    container(icon(which, 12.0, tint))
        .center_x(20)
        .center_y(20)
        .style(panel(tint.scale_alpha(0.14), tint.scale_alpha(0.35), 6.0))
        .into()
}

/// "Sender → receiver · 14:32".
fn header<'a>(project: &Project, said: &Row) -> iced::widget::Row<'a, Message> {
    let mut head = row![
        avatar(project, said.sender),
        text(name(said.sender))
            .size(12)
            .font(bold())
            .color(color(project, said.sender)),
        text("→")
            .size(12)
            .color(MUTED)
            .shaping(text::Shaping::Advanced),
        text(name(said.receiver)).size(12).color(MUTED),
    ]
    .spacing(6)
    .align_y(Center);
    if let Some(time) = time(said.at) {
        head = head.push(text("·").size(11).color(MUTED)).push(time);
    }
    head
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
fn quoted<'a>(project: &Project, quote: &Quote, target: Option<Key>) -> El<'a> {
    let mut said = Column::new().spacing(2).width(Fill);
    if let Quote::Message { from, at, .. } = quote {
        let mut head = row![
            text(name(*from))
                .size(11)
                .font(bold())
                .color(color(project, *from))
        ]
        .spacing(6);
        if let Some((short, _)) = times(*at) {
            head = head.push(text(short).size(11).color(MUTED));
        }
        said = said.push(head);
    }
    said = said.push(
        text(excerpt(quote.words()))
            .size(12)
            .color(MUTED)
            .shaping(text::Shaping::Advanced),
    );
    let bar = bar();
    button(row![bar, said].spacing(8).height(iced::Shrink))
        .width(Fill)
        .padding([5, 8])
        .style(ghost(true))
        .on_press_maybe(target.map(|key| Message::Chat(Event::Jump(key))))
        .into()
}

/// The blue bar at the side of a quote.
pub fn bar<'a>() -> El<'a> {
    container(Space::new().width(3).height(Fill))
        .style(panel(BLUE.scale_alpha(0.7), Color::TRANSPARENT, 2.0))
        .into()
}

/// The Quote button and the Copy button of a message. With part of the words
/// `picked` (selected), Quote takes only that part.
fn copy_and_quote<'a>(words: &str, picked: Option<&str>) -> El<'a> {
    let (label, quote) = match picked {
        Some(picked) => (crate::words::QUOTE_SELECTION, picked),
        None => (crate::words::QUOTE, words),
    };
    row![
        button(text(label).size(11).color(MUTED))
            .padding([3, 6])
            .style(ghost(false))
            .on_press(Message::QuoteWords(quote.to_owned())),
        copy_button(words),
    ]
    .align_y(Center)
    .into()
}

/// The quote inside a message the user sent: a bar and the start of the words.
fn sent_strip<'a>(words: &str) -> El<'a> {
    let bar = bar();
    row![
        bar,
        text(excerpt(words))
            .size(12)
            .color(MUTED)
            .shaping(text::Shaping::Advanced)
    ]
    .spacing(8)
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
            Some(thumb) => image(thumb).width(72).height(72).into(),
            None => text(format!("Image {}", index + 1))
                .size(12)
                .color(TEXT)
                .into(),
        };
        button(face)
            .padding(3)
            .style(ghost(false))
            .on_press(Message::OpenImage((*path).to_owned()))
            .into()
    });
    iced::widget::Row::with_children(items)
        .spacing(6)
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
}

/// The small button that starts moving a message to a card's thread.
fn move_button<'a>(entry: &crate::model::Entry) -> El<'a> {
    button(text("Move to card…").size(11).color(MUTED))
        .padding([3, 6])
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
    button(text(entry.text.clone()).size(12).color(BLUE))
        .padding([3, 6])
        .style(ghost(false))
        .on_press(Message::OpenThread(thread))
        .into()
}

/// A message between the user and an agent, or between agents. `mine` is set
/// for what the chat's agent said.
pub fn view<'a>(look: Look<'a, '_>, said: &Row<'a>, mine: bool) -> El<'a> {
    let Some(entry) = said.entry else {
        return Space::new().into();
    };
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
    // Words selected in the message: Quote takes only those.
    let picked = if from_user {
        look.texts.selected(true, words)
    } else {
        look.texts
            .selected(false, words)
            .or_else(|| chatlog::cut(words).and_then(|first| look.texts.selected(false, first)))
    };
    let picked = picked.as_deref();
    let mut all = Column::new().spacing(6);
    if !look.stacked {
        let mut head = header(look.project, said);
        if !words.is_empty() {
            head = if from_user {
                row![space::horizontal(), copy_and_quote(words, picked), head]
                    .spacing(6)
                    .align_y(Center)
            } else {
                head.push(space::horizontal())
                    .push(copy_and_quote(words, picked))
            };
        } else if from_user {
            head = row![space::horizontal(), head];
        }
        all = all.push(head);
    }
    if let Some((quote, target)) = &look.quote {
        all = all.push(quoted(look.project, quote, *target));
    }
    if from_user {
        if let Some(sent) = &sent_quote {
            all = all.push(row![space::horizontal(), sent_strip(sent)]);
        }
        // An editor alone is as wide as it may be, so the bubble is told the
        // width of its words.
        if !pictures.is_empty() {
            all = all.push(row![
                space::horizontal(),
                thumbnails(&pictures, look.thumbs)
            ]);
        }
        if words.is_empty() {
            return container(all.max_width(WIDEST)).align_right(Fill).into();
        }
        let width = words_width(words, 13.0, Font::DEFAULT, 394.0);
        let ink = Ink {
            line_height: 1.3,
            ..Ink::default()
        };
        let bubble = container(container(look.texts.show(true, words, ink)).width(width))
            .padding([9, 13])
            .style(panel(
                mix(CARD, VIOLET, 0.30),
                VIOLET.scale_alpha(0.5),
                14.0,
            ));
        let mut line = row![space::horizontal()].spacing(4);
        if look.movable && entry.thread == crate::model::Thread::General {
            line = line.push(move_button(entry));
        }
        // Without a header the copy button sits beside the bubble.
        if look.stacked {
            line = line.push(copy_and_quote(words, picked));
        }
        all = all.push(line.push(bubble));
        return container(all.max_width(WIDEST)).align_right(Fill).into();
    }
    if !words.is_empty() {
        let body = match chatlog::cut(words) {
            None => look.texts.show(false, words, Ink::default()),
            Some(first) => {
                let label = if look.open { "Show less" } else { "Show more" };
                let more = button(text(label).size(12).color(BLUE))
                    .padding([3, 6])
                    .style(ghost(false))
                    .on_press(look.toggle);
                let shown = if look.open { words } else { first };
                column![look.texts.show(false, shown, Ink::default()), more]
                    .spacing(6)
                    .into()
            }
        };
        all = all.push(if look.stacked {
            row![container(body).width(Fill), copy_and_quote(words, picked)]
                .spacing(6)
                .into()
        } else {
            body
        });
    }
    if !entry.chips.is_empty() {
        all = all.push(action_chips(&entry.chips));
    }
    // The agent's own replies lie on the chat itself; mail is a card, tinted
    // and set to the side it came from.
    if said.kind != Kind::Mail {
        return all.max_width(WIDEST).width(Fill).into();
    }
    let tint = if mine { GREEN } else { BLUE };
    let card = container(all)
        .width(Fill)
        .max_width(WIDEST)
        .padding(12)
        .style(panel(mix(LANE, tint, 0.07), tint.scale_alpha(0.3), 12.0));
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

/// A note of the app: a small line in the middle.
pub fn note<'a>(texts: &'a Texts, said: &Row<'a>) -> El<'a> {
    let Some(entry) = said.entry else {
        return Space::new().into();
    };
    let ink = Ink {
        size: 12.0,
        color: MUTED,
        ..Ink::default()
    };
    // The room the buttons beside it leave.
    let width = words_width(&entry.text, 12.0, Font::DEFAULT, 300.0);
    let mut line = row![
        icon(Icon::Alert, 12.0, ORANGE.scale_alpha(0.8)),
        container(texts.show(false, &entry.text, ink)).width(width),
    ]
    .spacing(8)
    .align_y(Center)
    .push(undo_button(entry))
    .push(copy_button(&entry.text));
    if let Some(time) = time(said.at) {
        line = line.push(time);
    }
    container(line).center_x(Fill).into()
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
    fn a_quote_is_the_start_of_the_message_on_one_line() {
        assert_eq!(excerpt("## Done\n\n**all** `good`"), "Done all good");
        assert_eq!(excerpt("The PR is open: #118."), "The PR is open: #118.");
        let long = excerpt(&"word ".repeat(100));
        assert_eq!(long.chars().count(), QUOTED);
        assert!(long.ends_with('…'));
    }
}
