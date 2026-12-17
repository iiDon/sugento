//! One row type for everything in a chat. Rows are a view: they are made from
//! the saved transcript and the live tool rows each time, and nothing of them
//! is saved.

// Some of this is only read by the next steps of the rebuild: tool rows and
// the threads.
#![allow(dead_code)]

use crate::add_repo::RepoLine;
use crate::model::{Agent, AgentId, Entry, MailId, Project, Thread, Who};
use crate::question::Question;
use crate::stream;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Id {
    /// The id of the transcript entry.
    Entry(u64),
    /// Mail this agent sent: its entry is in the receiver's chat.
    Sent(MailId),
    /// The temporary row for the words still being written.
    Streaming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Between the user and an agent.
    Message,
    /// Between agents.
    Mail,
    Tool,
    Question,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Party<'a> {
    User,
    App,
    /// An agent, by its address.
    Agent(&'a str),
}

#[derive(Debug, PartialEq)]
pub enum Block<'a> {
    Text(&'a str),
    /// A step in words, such as "Reading main.rs".
    ToolCall(&'a str),
    /// The first line of what the tool gave back.
    ToolResult(&'a str),
    Question(&'a Question),
    /// What a reply asked the app to do.
    Status(&'a [String]),
    /// The line of a repo the orchestrator added.
    Repo(&'a RepoLine),
}

#[derive(Debug)]
pub struct Row<'a> {
    /// Stays the same while the chat grows and old entries are dropped.
    pub id: Id,
    pub kind: Kind,
    pub blocks: Vec<Block<'a>>,
    pub state: stream::State,
    /// The tool call's id, while the turn that made it runs.
    pub call: Option<&'a str>,
    /// The entry id of the message that started the turn; 0 before the first.
    pub turn: u64,
    pub mail: Option<MailId>,
    pub reply_to: Option<MailId>,
    pub thread: Thread,
    pub sender: Party<'a>,
    pub receiver: Party<'a>,
    /// Unix seconds; 0 = unknown.
    pub at: u64,
    /// The saved entry the row shows; none while it is still being written.
    pub entry: Option<&'a Entry>,
}

/// What a reply quotes.
#[derive(Debug, PartialEq)]
pub enum Quote<'a> {
    Message {
        words: &'a str,
        from: Party<'a>,
        /// Whose chat keeps it, and as which entry.
        holder: AgentId,
        entry: u64,
        at: u64,
    },
    /// The message it answers was dropped from its chat.
    Earlier,
}

impl<'a> Quote<'a> {
    pub fn words(&self) -> &'a str {
        match self {
            Quote::Message { words, .. } => words,
            Quote::Earlier => "earlier message",
        }
    }
}

/// The message a row answers. The mail may sit in another agent's chat: the
/// one who received it keeps it.
pub fn quote(project: &Project, reply_to: MailId) -> Quote<'_> {
    project
        .agents
        .iter()
        .flat_map(|agent| agent.transcript.iter().map(move |entry| (agent, entry)))
        .find(|(_, entry)| entry.mail == Some(reply_to))
        .map_or(Quote::Earlier, |(agent, entry)| Quote::Message {
            words: &entry.text,
            from: match &entry.who {
                Who::From(other) => Party::Agent(other),
                Who::System => Party::App,
                _ => Party::User,
            },
            holder: agent.id,
            entry: entry.id,
            at: entry.at,
        })
}

/// The mail this agent sent, oldest first. Rows are a view: each is read from
/// the chat of the agent that received it.
pub fn sent<'a>(project: &'a Project, agent: &'a Agent) -> Vec<Row<'a>> {
    let me = Party::Agent(&agent.name);
    let mut rows: Vec<Row> = project
        .agents
        .iter()
        .filter(|other| other.id != agent.id)
        .flat_map(|other| other.transcript.iter().map(move |entry| (other, entry)))
        .filter_map(|(other, entry)| {
            let mail = entry.mail?;
            if !matches!(&entry.who, Who::From(from) if *from == agent.name) {
                return None;
            }
            Some(Row {
                id: Id::Sent(mail),
                kind: Kind::Mail,
                blocks: vec![Block::Text(&entry.text)],
                state: stream::State::Done,
                call: None,
                turn: 0,
                mail: Some(mail),
                reply_to: entry.reply_to,
                thread: entry.thread,
                sender: me,
                receiver: Party::Agent(&other.name),
                at: entry.at,
                entry: Some(entry),
            })
        })
        .collect();
    rows.sort_by_key(|row| (row.at, row.mail));
    rows
}

/// What the agent is writing right now, without its action block.
pub fn live_text(agent: &Agent) -> &str {
    agent
        .live
        .split("```sugento")
        .next()
        .unwrap_or_default()
        .trim()
}

/// The rows of an agent's chat from entry number `from` on: one for each
/// entry, in order, then one for the words being written, if any.
pub fn rows(agent: &Agent, from: usize) -> Vec<Row<'_>> {
    let me = Party::Agent(&agent.name);
    let (before, entries) = agent.transcript.split_at(from.min(agent.transcript.len()));
    let starts = |entry: &Entry| matches!(entry.who, Who::User | Who::From(_));
    let mut turn = before
        .iter()
        .rev()
        .find(|entry| starts(entry))
        .map_or(0, |entry| entry.id);
    // The tool calls of the running turn belong to the last steps.
    let live: &[stream::Row] = if agent.busy { &agent.rows } else { &[] };
    let mut steps_left = entries.iter().filter(|e| e.who == Who::Tool).count();
    let mut rows: Vec<Row> = entries
        .iter()
        .map(|entry| {
            if starts(entry) {
                turn = entry.id;
            }
            let (kind, sender, receiver) = match &entry.who {
                Who::User => (Kind::Message, Party::User, me),
                Who::Agent if entry.question.is_some() => (Kind::Question, me, Party::User),
                Who::Agent => (Kind::Message, me, Party::User),
                Who::From(other) => (Kind::Mail, Party::Agent(other), me),
                Who::Tool => (Kind::Tool, me, me),
                Who::System => (Kind::System, Party::App, Party::User),
            };
            let mut state = stream::State::Done;
            let mut call = None;
            let mut blocks = Vec::new();
            if entry.who == Who::Tool {
                blocks.push(Block::ToolCall(&entry.text));
                if let Some(running) = live.len().checked_sub(steps_left).map(|at| &live[at]) {
                    state = running.state;
                    call = Some(running.id.as_str());
                    blocks.extend(running.result().map(Block::ToolResult));
                }
                steps_left -= 1;
            } else if !entry.text.is_empty() {
                blocks.push(Block::Text(&entry.text));
            }
            blocks.extend(entry.question.as_ref().map(Block::Question));
            if !entry.chips.is_empty() {
                blocks.push(Block::Status(&entry.chips));
            }
            blocks.extend(entry.repo_line.as_ref().map(Block::Repo));
            Row {
                id: Id::Entry(entry.id),
                kind,
                blocks,
                state,
                call,
                turn,
                mail: entry.mail,
                reply_to: entry.reply_to,
                thread: entry.thread,
                sender,
                receiver,
                at: entry.at,
                entry: Some(entry),
            }
        })
        .collect();
    let words = live_text(agent);
    if agent.busy && !words.is_empty() {
        rows.push(Row {
            id: Id::Streaming,
            kind: Kind::Message,
            blocks: vec![Block::Text(words)],
            state: stream::State::Running,
            call: None,
            turn,
            mail: None,
            reply_to: None,
            thread: Thread::General,
            sender: me,
            receiver: Party::User,
            at: 0,
            entry: None,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ModelSpec, Role};

    fn agent(name: &str) -> Agent {
        let spec = ModelSpec::parse("claude:haiku").unwrap();
        Agent::new(1, name.to_owned(), Role::Chief, spec, Default::default())
    }

    #[test]
    fn every_kind_of_entry_has_its_row() {
        let mut chief = agent("chief");
        chief.push(Who::User, "do it");
        chief.push(Who::Agent, "On it.");
        chief.push(Who::From("lead:web".to_owned()), "done");
        chief.push(Who::Tool, "Reading a");
        crate::question::ask(&mut chief, 9, "Which one?", Vec::new());
        chief.push(Who::System, "A note.");
        chief.transcript[1].chips = vec!["told lead:web".to_owned()];
        chief.transcript[2].mail = Some(4);

        let all = rows(&chief, 0);
        let kinds: Vec<Kind> = all.iter().map(|row| row.kind).collect();
        use Kind::*;
        assert_eq!(kinds, [Message, Message, Mail, Tool, Question, System]);
        let ids: Vec<Id> = all.iter().map(|row| row.id).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6].map(Id::Entry));
        let me = Party::Agent("chief");
        assert_eq!((all[0].sender, all[0].receiver), (Party::User, me));
        assert_eq!((all[1].sender, all[1].receiver), (me, Party::User));
        assert_eq!(all[2].sender, Party::Agent("lead:web"));
        assert_eq!((all[2].receiver, all[2].mail), (me, Some(4)));
        assert!(all[2].at > 0);
        assert_eq!(all[1].blocks[0], Block::Text("On it."));
        assert!(matches!(all[1].blocks[1], Block::Status(_)));
        assert_eq!(all[3].blocks, [Block::ToolCall("Reading a")]);
        assert!(matches!(all[4].blocks[1], Block::Question(q) if q.id == 9));
        assert_eq!(all[5].sender, Party::App);
        let turns: Vec<u64> = all.iter().map(|row| row.turn).collect();
        assert_eq!(turns, [1, 1, 3, 3, 3, 3]);
        // Rows from the middle of the chat still know their turn.
        assert_eq!(rows(&chief, 3)[0].turn, 3);
    }

    #[test]
    fn a_running_turn_adds_results_and_a_streaming_row() {
        let mut chief = agent("chief");
        crate::demo::live_turn(&mut chief);
        chief.live = "Almost\n```sugento\n[]".to_owned();
        let all = rows(&chief, 0);
        use stream::State::*;
        let states: Vec<stream::State> = all[2..5].iter().map(|row| row.state).collect();
        assert_eq!(states, [Done, Failed, Running]);
        assert_eq!(all[2].call, Some("1"));
        assert_eq!(all[3].blocks[1], Block::ToolResult("File does not exist."));
        let last = all.last().unwrap();
        assert_eq!((last.id, last.state), (Id::Streaming, Running));
        assert_eq!(last.blocks, [Block::Text("Almost")]);
    }

    #[test]
    fn a_reply_to_a_dropped_message_quotes_an_earlier_message() {
        let mut project = crate::demo::state().projects.remove(0);
        let other = &mut project.agents[1];
        other.push(Who::From("chief".to_owned()), "Build it");
        other.transcript.last_mut().unwrap().mail = Some(1);
        assert_eq!(quote(&project, 1).words(), "Build it");
        for _ in 0..400 {
            project.agents[1].push(Who::Tool, "Reading a");
        }
        assert_eq!(quote(&project, 1), Quote::Earlier);
        assert_eq!(quote(&project, 1).words(), "earlier message");
    }

    #[test]
    fn mail_sent_to_others_and_what_it_answers() {
        let mut project = crate::demo::state().projects.remove(0);
        let (chief, lead) = (project.agents[0].id, project.agents[1].id);
        let name = project.agents[1].name.clone();
        project.deliver(lead, "chief", "Build it");
        let asked = project.last_mail;
        project.deliver_reply(chief, &name, "Built.", Some(asked));
        let sent = sent(&project, &project.agents[1]);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].id, Id::Sent(project.last_mail));
        assert_eq!(sent[0].receiver, Party::Agent("chief"));
        assert_eq!(sent[0].reply_to, Some(asked));
        let Quote::Message {
            words,
            from,
            holder,
            ..
        } = quote(&project, asked)
        else {
            panic!("no quote");
        };
        assert_eq!(
            (words, from, holder),
            ("Build it", Party::Agent("chief"), lead)
        );
    }
}
