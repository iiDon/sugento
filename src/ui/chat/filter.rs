//! The chips on top of a chat with agent mail, to read one conversation at a
//! time: All, With me, With <agent>.

use crate::focus::button;
use iced::widget::{Row as Line, container, text};
use iced::{Fill, Padding};

use super::Event;
use super::message::name;
use super::row::{Kind, Party, Row};
use crate::Message;
use crate::ui::{El, nav};

/// At most this many agents get a chip: the ones heard from last.
const MOST: usize = 5;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    /// Between the user and the agent.
    Me,
    /// Between the agent and the one at this address.
    With(String),
}

impl Filter {
    /// Whether a row shows. Errors and other app notes, and questions, are
    /// never hidden: the user may have to act on them. Steps belong to no
    /// conversation, so they show only in `All`.
    pub fn shows(&self, row: &Row) -> bool {
        if matches!(row.kind, Kind::System | Kind::Question) {
            return true;
        }
        let said = matches!(row.kind, Kind::Message | Kind::Mail);
        let between = |party: Party| row.sender == party || row.receiver == party;
        match self {
            Filter::All => true,
            Filter::Me => said && between(Party::User),
            Filter::With(address) => said && between(Party::Agent(address)),
        }
    }
}

/// The agents this chat has mail with, the latest first.
pub fn partners<'a>(received: &[Row<'a>], sent: &[Row<'a>]) -> Vec<&'a str> {
    let from = received
        .iter()
        .filter(|row| row.kind == Kind::Mail)
        .map(|row| (row.at, row.sender));
    let to = sent.iter().map(|row| (row.at, row.receiver));
    let mut all: Vec<(u64, Party)> = from.chain(to).collect();
    all.sort_by_key(|&(at, _)| std::cmp::Reverse(at));
    let mut partners = Vec::new();
    for (_, party) in all {
        if let Party::Agent(address) = party
            && !partners.contains(&address)
        {
            partners.push(address);
        }
    }
    partners
}

/// The row of chips; nothing for a chat without agent mail.
pub fn chips<'a>(partners: &[&str], on: &Filter) -> Option<El<'a>> {
    if partners.is_empty() {
        return None;
    }
    let mut shown: Vec<&str> = partners.iter().take(MOST).copied().collect();
    // The picked one keeps its chip, however long ago it was heard from.
    if let Filter::With(address) = on
        && !shown.contains(&address.as_str())
    {
        shown.extend(partners.iter().find(|&&partner| partner == address));
    }
    let all = [
        (Filter::All, "All".to_owned()),
        (Filter::Me, "With me".to_owned()),
    ];
    let with = shown.into_iter().map(|address| {
        let label = format!("With {}", name(Party::Agent(address)));
        (Filter::With(address.to_owned()), label)
    });
    let chips = all.into_iter().chain(with).map(|(filter, label)| {
        button(text(label).size(12))
            .padding([4, 10])
            .style(nav(filter == *on))
            .on_press(Message::Chat(Event::Filter(filter)))
            .into()
    });
    let line = Line::with_children(chips).spacing(6).wrap();
    Some(
        container(line)
            .width(Fill)
            .padding(Padding::new(8.0).left(14).right(14))
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Who;
    use crate::ui::chat::row::{rows, sent};

    #[test]
    fn errors_and_questions_are_never_hidden() {
        let mut project = crate::demo::state().projects.remove(0);
        let chief = &mut project.agents[0];
        chief.transcript.clear();
        crate::question::ask(chief, 9, "Which one?", Vec::new());
        chief.push(Who::System, "The turn failed.");
        let rows = rows(chief, 0);
        assert_eq!([rows[0].kind, rows[1].kind], [Kind::Question, Kind::System]);
        for filter in [Filter::Me, Filter::With("lead:web".to_owned())] {
            assert!(rows.iter().all(|row| filter.shows(row)), "{filter:?}");
        }
    }

    #[test]
    fn each_chip_shows_its_own_conversation() {
        let mut project = crate::demo::state().projects.remove(0);
        let lead = project.agents[1].id;
        let (me, other) = (
            project.agents[1].name.clone(),
            project.agents[2].name.clone(),
        );
        project.agents[1].transcript.clear();
        project.agents[1].push(Who::User, "do it");
        project.agents[1].push(Who::Tool, "Reading a");
        project.agents[1].push(Who::Agent, "Done.");
        project.deliver(lead, "chief", "Build it");
        project.deliver(project.agents[2].id, &me, "Help me");
        let agent = &project.agents[1];
        let (received, sent) = (rows(agent, 0), sent(&project, agent));
        let found = partners(&received, &sent);
        assert_eq!(found.len(), 2);
        assert!(found.contains(&"chief") && found.contains(&other.as_str()));

        let count = |filter: Filter| {
            let all = received.iter().chain(&sent);
            all.filter(|row| filter.shows(row)).count()
        };
        assert_eq!(count(Filter::All), 5);
        assert_eq!(count(Filter::Me), 2);
        assert_eq!(count(Filter::With("chief".to_owned())), 1);
        assert_eq!(count(Filter::With(other)), 1);
    }
}
