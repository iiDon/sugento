//! Who may do what: one table for the actions, one for who may write to whom.
//!
//! The caller is always named by the app, from whose turn wrote the action
//! block (later: from its token), never from anything the agent writes.

use crate::actions::Action;
use crate::model::{AgentId, Project, Role};

/// Who asks for an action.
#[derive(Clone, Debug)]
pub struct Caller {
    /// Its project's place in the list.
    pub project: usize,
    pub agent: AgentId,
    /// The role, which also holds the caller's own repo and card.
    pub role: Role,
}

impl Caller {
    /// The agent whose turn it is; `None` when it left the project.
    pub fn of(index: usize, project: &Project, agent: AgentId) -> Option<Self> {
        let role = project.agent(agent)?.role.clone();
        Some(Self {
            project: index,
            agent,
            role,
        })
    }
}

/// The kinds of action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Tell,
    Spawn,
    Queue,
    Report,
    AskUser,
    Done,
    SetSteps,
    UpdateStep,
    SetBadges,
    SetFields,
    SetLinks,
    SetStatusLine,
    SetProgress,
    SetNote,
    SetEmoji,
    SetAccent,
    Suggest,
    AddRepo,
    /// Any change to the board's columns.
    Columns,
    SuggestColumn,
    FinishCard,
    ReopenCard,
    MoveCard,
    MoveToThread,
    /// The project goal and the decisions list.
    Brief,
    RequestReview,
    /// GitHub sub-issues and labels.
    Issues,
    StatusReport,
}

impl Verb {
    pub fn of(action: &Action) -> Self {
        match action {
            Action::Tell { .. } => Self::Tell,
            Action::Spawn { .. } => Self::Spawn,
            Action::Queue { .. } => Self::Queue,
            Action::Report { .. } => Self::Report,
            Action::AskUser { .. } => Self::AskUser,
            Action::Done { .. } => Self::Done,
            Action::SetSteps { .. } => Self::SetSteps,
            Action::UpdateStep { .. } => Self::UpdateStep,
            Action::SetBadges { .. } => Self::SetBadges,
            Action::SetFields { .. } => Self::SetFields,
            Action::SetLinks { .. } => Self::SetLinks,
            Action::SetStatusLine { .. } => Self::SetStatusLine,
            Action::SetProgress(..) => Self::SetProgress,
            Action::SetNote(..) => Self::SetNote,
            Action::SetEmoji(..) => Self::SetEmoji,
            Action::SetAccent(..) => Self::SetAccent,
            Action::Suggest { .. } => Self::Suggest,
            Action::AddRepo { .. } => Self::AddRepo,
            Action::SetColumns { .. }
            | Action::AddColumn { .. }
            | Action::RenameColumn { .. }
            | Action::MoveColumn { .. }
            | Action::RemoveColumn { .. } => Self::Columns,
            Action::SuggestColumn { .. } => Self::SuggestColumn,
            Action::FinishCard { .. } => Self::FinishCard,
            Action::ReopenCard { .. } => Self::ReopenCard,
            Action::MoveCard { .. } => Self::MoveCard,
            Action::MoveToThread { .. } => Self::MoveToThread,
            Action::NoteDecision { .. } | Action::SetGoal { .. } => Self::Brief,
            Action::RequestReview { .. } => Self::RequestReview,
            Action::SubIssue { .. } | Action::SetLabels { .. } => Self::Issues,
            Action::StatusReport(_) => Self::StatusReport,
        }
    }
}

/// How far a role's right to an action goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    No,
    Yes,
    /// Only on cards and tasks of the caller's own repo.
    OwnRepo,
    /// Only on the caller's own card.
    OwnCard,
}

use Reach::{No, OwnCard, OwnRepo, Yes};

/// Columns: orchestrator, team lead, worker.
#[rustfmt::skip]
pub const MAY: [(Verb, [Reach; 3]); 28] = [
    (Verb::Tell,       [Yes, Yes,     Yes]),
    (Verb::AskUser,    [Yes, Yes,     Yes]),
    (Verb::Report,     [No,  Yes,     OwnCard]),
    (Verb::Done,       [No,  No,      OwnCard]),
    (Verb::Spawn,      [No,  OwnRepo, No]),
    (Verb::Queue,      [No,  OwnRepo, No]),
    (Verb::SetSteps,   [Yes, OwnRepo, OwnCard]),
    (Verb::UpdateStep, [Yes, OwnRepo, OwnCard]),
    (Verb::SetBadges,  [Yes, OwnRepo, OwnCard]),
    (Verb::SetFields,  [Yes, OwnRepo, OwnCard]),
    (Verb::SetLinks,   [Yes, OwnRepo, OwnCard]),
    (Verb::SetStatusLine,  [Yes, OwnRepo, OwnCard]),
    (Verb::SetProgress, [Yes, OwnRepo, OwnCard]),
    (Verb::SetNote,    [Yes, OwnRepo, OwnCard]),
    (Verb::SetEmoji,   [Yes, OwnRepo, OwnCard]),
    (Verb::SetAccent,  [Yes, OwnRepo, OwnCard]),
    (Verb::Suggest,    [Yes, Yes,     Yes]),
    (Verb::AddRepo,    [Yes, No,      No]),
    (Verb::Columns,    [Yes, No,      No]),
    (Verb::SuggestColumn, [No, Yes,   No]),
    (Verb::FinishCard, [Yes, OwnRepo, No]),
    (Verb::ReopenCard, [Yes, OwnRepo, No]),
    (Verb::MoveCard,   [Yes, OwnRepo, No]),
    (Verb::MoveToThread, [Yes, No,    No]),
    (Verb::Brief,      [Yes, No,      No]),
    (Verb::RequestReview, [No, OwnRepo, No]),
    (Verb::Issues,     [No,  OwnRepo, No]),
    (Verb::StatusReport, [Yes, No,    No]),
];

/// Who may `tell` whom. Rows: the sender; columns: orchestrator, team lead,
/// worker. Writing to yourself is never allowed. Design v2 of #124 would keep
/// workers from the orchestrator; that is not applied and needs its own
/// decision.
#[rustfmt::skip]
const SEND: [[bool; 3]; 3] = [
    // orchestrator (there is only one, so never to its own kind)
    [false, true, true],
    // team lead
    [true,  true, true],
    // worker
    [true,  true, true],
];

fn column(role: &Role) -> usize {
    match role {
        Role::Chief => 0,
        Role::Lead { .. } => 1,
        Role::Worker { .. } => 2,
    }
}

pub fn reach(role: &Role, verb: Verb) -> Reach {
    let row = MAY.iter().find(|(v, _)| *v == verb);
    row.map_or(No, |(_, by_role)| by_role[column(role)])
}

/// Why this role may not use this kind of action at all.
pub fn may(role: &Role, verb: Verb) -> Result<(), &'static str> {
    if reach(role, verb) != No {
        return Ok(());
    }
    Err(match verb {
        Verb::Spawn => "Only team leads can start workers.",
        Verb::Queue => "Only team leads can queue tasks.",
        Verb::AddRepo => "Only the orchestrator can add a repo.",
        Verb::Columns => {
            "Only the orchestrator changes the columns. A team lead may `suggest_column`."
        }
        Verb::SuggestColumn => "Only team leads suggest columns.",
        Verb::Done => "Only workers use `done`.",
        Verb::FinishCard | Verb::ReopenCard | Verb::MoveCard => {
            "Only team leads and the orchestrator move, end or reopen cards."
        }
        Verb::MoveToThread => "Only the orchestrator moves talk between threads.",
        Verb::Brief => "Only the orchestrator writes decisions and the project goal.",
        Verb::RequestReview => "Only team leads can ask for a review.",
        Verb::Issues => "Only team leads organise issues and labels.",
        Verb::StatusReport => "Only the orchestrator writes status reports.",
        Verb::Report => {
            "You report to nobody. Answer the user in your reply, or `tell` another agent."
        }
        _ => "Your role may not do that.",
    })
}

/// Why a message from one role to another is not allowed.
pub fn may_send(from: &Role, to: &Role) -> Result<(), &'static str> {
    if SEND[column(from)][column(to)] {
        Ok(())
    } else {
        Err("You cannot message yourself.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHIEF: Role = Role::Chief;
    const LEAD: Role = Role::Lead { repo: 0 };
    const WORKER: Role = Role::Worker { repo: 0, card: 1 };

    #[test]
    fn the_action_table_row_by_row() {
        let rows = [
            (Verb::Tell, Yes, Yes, Yes),
            (Verb::AskUser, Yes, Yes, Yes),
            (Verb::Report, No, Yes, OwnCard),
            (Verb::Done, No, No, OwnCard),
            (Verb::Spawn, No, OwnRepo, No),
            (Verb::Queue, No, OwnRepo, No),
            (Verb::SetSteps, Yes, OwnRepo, OwnCard),
            (Verb::UpdateStep, Yes, OwnRepo, OwnCard),
            (Verb::SetBadges, Yes, OwnRepo, OwnCard),
            (Verb::SetFields, Yes, OwnRepo, OwnCard),
            (Verb::SetLinks, Yes, OwnRepo, OwnCard),
            (Verb::SetStatusLine, Yes, OwnRepo, OwnCard),
            (Verb::SetProgress, Yes, OwnRepo, OwnCard),
            (Verb::SetNote, Yes, OwnRepo, OwnCard),
            (Verb::SetEmoji, Yes, OwnRepo, OwnCard),
            (Verb::SetAccent, Yes, OwnRepo, OwnCard),
            (Verb::Suggest, Yes, Yes, Yes),
            (Verb::AddRepo, Yes, No, No),
            (Verb::Columns, Yes, No, No),
            (Verb::SuggestColumn, No, Yes, No),
            (Verb::FinishCard, Yes, OwnRepo, No),
            (Verb::ReopenCard, Yes, OwnRepo, No),
            (Verb::MoveCard, Yes, OwnRepo, No),
            (Verb::MoveToThread, Yes, No, No),
            (Verb::Brief, Yes, No, No),
            (Verb::RequestReview, No, OwnRepo, No),
            (Verb::Issues, No, OwnRepo, No),
            (Verb::StatusReport, Yes, No, No),
        ];
        assert_eq!(rows.len(), MAY.len());
        for (verb, chief, lead, worker) in rows {
            for (role, wanted) in [(CHIEF, chief), (LEAD, lead), (WORKER, worker)] {
                assert_eq!(reach(&role, verb), wanted, "{verb:?} by {role:?}");
                assert_eq!(
                    may(&role, verb).is_ok(),
                    wanted != No,
                    "{verb:?} by {role:?}"
                );
            }
        }
    }

    #[test]
    fn who_may_send_row_by_row() {
        let rows = [
            (CHIEF, false, true, true),
            (LEAD, true, true, true),
            (WORKER, true, true, true),
        ];
        for (from, chief, lead, worker) in rows {
            for (to, wanted) in [(CHIEF, chief), (LEAD, lead), (WORKER, worker)] {
                assert_eq!(may_send(&from, &to).is_ok(), wanted, "{from:?} to {to:?}");
            }
        }
    }
}
