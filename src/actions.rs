//! How agents ask the app to do things.
//!
//! An agent ends its reply with a fenced block named `sugento` that holds a JSON
//! list of actions. The app reads the block and carries the actions out.

use std::hash::{DefaultHasher, Hash, Hasher};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::card_design::{Badge, Field, Link, Step, StepState};
use crate::card_tools::Outcome;
use crate::column_actions::Spec;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Action {
    /// Send a message to another agent by address.
    Tell {
        to: String,
        text: String,
        /// Urgent: a busy agent is interrupted and gets this as its next
        /// turn. Without it the message waits for the end of the turn.
        #[serde(default)]
        now: bool,
    },
    /// Leads only: start a worker on one task.
    Spawn {
        title: String,
        task: String,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        model: Option<String>,
        /// The GitHub issue this task belongs to.
        #[serde(default)]
        issue: Option<u64>,
    },
    /// Leads only: plan a task; the app starts it when it may.
    Queue {
        title: String,
        task: String,
        issue: u64,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        files: Vec<String>,
        /// Issues that must be merged first.
        #[serde(default)]
        after: Vec<u64>,
    },
    /// Send an important report to whoever the agent reports to.
    Report { text: String },
    /// Orchestrator only: status for the user, drawn as one card.
    StatusReport(crate::status_card::Report),
    /// Orchestrator only: make a new repo and add it to the project.
    AddRepo {
        name: String,
        /// One folder name; the app picks where it goes. Default: `name`.
        #[serde(default)]
        folder: Option<String>,
        #[serde(default)]
        why: String,
        #[serde(default)]
        github: Option<String>,
    },
    /// Orchestrator only: all the board's columns at once, in order.
    SetColumns {
        #[serde(default)]
        columns: Vec<Spec>,
    },
    /// Orchestrator only: one more column, after another or at the end.
    AddColumn {
        #[serde(flatten)]
        column: Spec,
        #[serde(default)]
        after: Option<String>,
    },
    /// Orchestrator only. `column` is the name it has now.
    RenameColumn {
        column: String,
        name: String,
        #[serde(default)]
        meaning: Option<String>,
    },
    /// Orchestrator only: after another column, or to the front.
    MoveColumn {
        column: String,
        #[serde(default)]
        after: Option<String>,
    },
    /// Orchestrator only. Its cards move to a column of the same kind.
    RemoveColumn { column: String },
    /// Team leads only: ask the orchestrator for a new column.
    SuggestColumn {
        #[serde(flatten)]
        spec: Spec,
        #[serde(default)]
        why: String,
    },
    /// A decision only the human can make.
    AskUser {
        text: String,
        /// Fixed answers the user may pick from.
        #[serde(default)]
        options: Vec<String>,
    },
    /// Workers only: the task is finished.
    Done {
        #[serde(default)]
        summary: String,
    },
    /// Leads and the orchestrator: end a card's task.
    FinishCard {
        card: u64,
        outcome: Outcome,
        /// A done column; the first one when left out.
        #[serde(default)]
        column: Option<String>,
        summary: String,
    },
    /// Leads and the orchestrator: take an ended task up again.
    ReopenCard {
        card: u64,
        #[serde(default)]
        column: Option<String>,
        reason: String,
    },
    /// Orchestrator only: the user's latest message in General is about this
    /// card; it and its answer move to the card's thread.
    MoveToThread { card: u64 },
    /// Orchestrator only: one line on a decision, which every thread is told.
    /// `card` defaults to the card of the thread it is written in.
    NoteDecision {
        #[serde(default)]
        card: Option<u64>,
        text: String,
    },
    /// Orchestrator only: the project goal in one or two lines, which every
    /// thread is told. Empty clears it.
    SetGoal { text: String },
    /// Leads only: look at a card's pull request now, so a review starts as
    /// soon as the app's own rules allow one.
    RequestReview { card: u64 },
    /// Leads only: put an issue under a parent issue as a GitHub sub-issue.
    /// `issue` names an existing issue; without it a new one is made from
    /// `title` and `body`. `labels` go on it too (made when missing).
    SubIssue {
        parent: u64,
        #[serde(default)]
        issue: Option<u64>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        body: String,
        #[serde(default)]
        labels: Vec<String>,
    },
    /// Leads only: add `labels` to an issue (made when missing) and take
    /// `remove` off. Its other labels stay.
    SetLabels {
        issue: u64,
        #[serde(default)]
        labels: Vec<String>,
        #[serde(default)]
        remove: Vec<String>,
    },
    /// Leads and the orchestrator: put a card in another column.
    MoveCard {
        card: u64,
        column: String,
        #[serde(default)]
        reason: Option<String>,
    },
    /// The steps on a task card. A worker may leave out `card`.
    SetSteps {
        #[serde(default)]
        card: Option<u64>,
        steps: Vec<Step>,
    },
    /// The state of one step, counted from 1.
    UpdateStep {
        #[serde(default)]
        card: Option<u64>,
        index: usize,
        state: StepState,
    },
    /// Up to 4 short badges on a task card. A worker may leave out `card`.
    SetBadges {
        #[serde(default)]
        card: Option<u64>,
        badges: Vec<Badge>,
    },
    /// Up to 6 label and value rows on a task card.
    SetFields {
        #[serde(default)]
        card: Option<u64>,
        fields: Vec<Field>,
    },
    /// Up to 4 https links on a task card.
    SetLinks {
        #[serde(default)]
        card: Option<u64>,
        links: Vec<Link>,
    },
    /// One short message the user may send next; shown as ghost text in the
    /// empty message box, and Tab accepts it. Empty clears it.
    Suggest { text: String },
    /// The one plain line under a card's title. Empty clears it.
    SetStatusLine {
        #[serde(default)]
        card: Option<u64>,
        text: String,
    },
    /// Percent done, 0 to 100. `null` clears the bar.
    SetProgress(ProgressArgs),
    /// A short note shown when the card is opened. Empty clears it.
    SetNote(NoteArgs),
    /// One emoji before the card's title. Empty clears it.
    SetEmoji(EmojiArgs),
    /// One colour of a fixed list. `null` clears it.
    SetAccent(AccentArgs),
}

/// The fields of the four look actions. A key that is not listed is refused,
/// and the one that matters must be there, so a mistyped key cannot clear
/// anything by accident.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProgressArgs {
    #[serde(default)]
    pub card: Option<u64>,
    /// A number from 0 to 100, or `null`. Checked when applied, so the error
    /// can say what is wrong.
    #[serde(deserialize_with = "present")]
    pub percent: Option<serde_json::Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NoteArgs {
    #[serde(default)]
    pub card: Option<u64>,
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EmojiArgs {
    #[serde(default)]
    pub card: Option<u64>,
    pub emoji: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AccentArgs {
    #[serde(default)]
    pub card: Option<u64>,
    /// A colour name, or `null`.
    #[serde(deserialize_with = "present")]
    pub accent: Option<String>,
}

/// An optional value that must be written down, `null` included.
fn present<'de, D, T>(from: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(from)
}

/// What an action did, as a short chip under the reply.
fn label(action: &Action) -> String {
    match action {
        Action::Tell { to, .. } if to.trim().eq_ignore_ascii_case("user") => "asked you".into(),
        Action::Tell { to, .. } => crate::words::sent_to(to),
        Action::Spawn { title, .. } => format!("started worker: {title}"),
        Action::Queue { title, .. } => format!("queued: {title}"),
        Action::Report { .. } => "sent a report".into(),
        Action::StatusReport(_) => "status report".into(),
        Action::AddRepo { name, .. } => format!("added repo: {name}"),
        Action::AskUser { .. } => "asked you".into(),
        Action::Done { .. } => "done".into(),
        Action::SetColumns { .. } => "set the columns".into(),
        Action::AddColumn { column, .. } => format!("added column: {}", column.name),
        Action::RenameColumn { name, .. } => format!("renamed column: {name}"),
        Action::MoveColumn { column, .. } => format!("moved column: {column}"),
        Action::RemoveColumn { column } => format!("removed column: {column}"),
        Action::SuggestColumn { spec, .. } => format!("suggested column: {}", spec.name),
        Action::FinishCard { card, outcome, .. } => {
            format!("ended card {card}: {}", outcome.word().to_lowercase())
        }
        Action::ReopenCard { card, .. } => format!("reopened card {card}"),
        Action::MoveCard { card, column, .. } => format!("moved card {card} to {column}"),
        Action::MoveToThread { card } => format!("moved to card {card}"),
        Action::NoteDecision { .. } => "noted a decision".into(),
        Action::SetGoal { .. } => "set the project goal".into(),
        Action::RequestReview { card } => format!("asked for a review of card {card}"),
        Action::SubIssue {
            parent,
            issue: Some(issue),
            ..
        } => format!("put #{issue} under #{parent}"),
        Action::SubIssue { parent, .. } => format!("new sub-issue of #{parent}"),
        Action::SetLabels { issue, .. } => format!("labelled #{issue}"),
        Action::SetSteps { .. } => "set steps".into(),
        Action::UpdateStep { index, .. } => format!("updated step {index}"),
        Action::SetBadges { .. } => "set badges".into(),
        Action::SetFields { .. } => "set fields".into(),
        Action::SetLinks { .. } => "set links".into(),
        Action::SetStatusLine { .. } => "set status".into(),
        Action::SetProgress(..) => "set progress".into(),
        Action::SetNote(..) => "set note".into(),
        Action::SetEmoji(..) => "set emoji".into(),
        Action::SetAccent(..) => "set accent".into(),
        Action::Suggest { .. } => "suggested a reply".into(),
    }
}

/// The chips for a reply: one for each action that could be read and that
/// `shown` keeps.
pub fn chips(text: &str, shown: impl Fn(&Action) -> bool) -> Vec<String> {
    let actions = parse(text).0;
    actions.iter().filter(|a| shown(a)).map(label).collect()
}

const OPEN: &str = "```sugento";
const CLOSE: &str = "```";

/// A streaming block is not in the outbox until its text arrives.
pub fn writing_block(text: &str, live: &str) -> bool {
    // A delta can end partway through the opening fence. The final Text
    // event clears the live buffer if this turns out to be ordinary prose.
    live.contains(OPEN)
        || (1..OPEN.len()).any(|n| live.ends_with(&OPEN[..n]))
        || text
            .rsplit_once(OPEN)
            .is_some_and(|(_, tail)| !tail.contains(CLOSE))
}

/// Splits a reply into the text for people and the JSON blocks.
fn split(text: &str) -> (String, Vec<String>) {
    let mut clean = String::new();
    let mut blocks = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        clean.push_str(&rest[..start]);
        let after = &rest[start + OPEN.len()..];
        match after.find(CLOSE) {
            Some(end) => {
                blocks.push(after[..end].trim().to_owned());
                rest = &after[end + CLOSE.len()..];
            }
            None => {
                // The block was never closed; still try to read it.
                blocks.push(after.trim().to_owned());
                rest = "";
            }
        }
    }
    clean.push_str(rest);
    (clean.trim().to_owned(), blocks)
}

/// The reply without its action blocks.
pub fn strip(text: &str) -> String {
    split(text).0
}

/// Names one call in a turn: the action's place in its block. The same block
/// written again names the same calls; two equal actions in one turn do not.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct CallKey {
    block: u64,
    index: usize,
}

/// All actions in a reply, plus a note for each block or action that could
/// not be read. A bad action does not stop the others.
pub fn parse(text: &str) -> (Vec<Action>, Vec<String>) {
    let (calls, errors) = parse_calls(text);
    (
        calls.into_iter().map(|(_, action)| action).collect(),
        errors,
    )
}

/// Like `parse`, with the key of each call.
pub fn parse_calls(text: &str) -> (Vec<(CallKey, Action)>, Vec<String>) {
    let mut actions = Vec::new();
    let mut errors = Vec::new();
    for block in split(text).1 {
        if block.is_empty() {
            continue;
        }
        let list = match serde_json::from_str::<Value>(&block) {
            Ok(Value::Array(list)) => list,
            Ok(one) => vec![one],
            Err(error) => {
                errors.push(format!(
                    "Your last action block was not valid JSON ({error}). Nothing in it was done."
                ));
                continue;
            }
        };
        // Keys are only compared inside one run of the app, or are carried out
        // before anything new is read, so this need not stay the same forever.
        let mut hasher = DefaultHasher::new();
        block.hash(&mut hasher);
        let block = hasher.finish();
        for (index, value) in list.into_iter().enumerate() {
            let kind = value["do"].as_str().unwrap_or("?").to_owned();
            match serde_json::from_value::<Action>(value) {
                Ok(action) => actions.push((CallKey { block, index }, action)),
                Err(error) => errors.push(format!(
                    "Action {} (`{kind}`) in your last block was skipped: {error}. The others were done.",
                    index + 1
                )),
            }
        }
    }
    (actions, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_list_and_strips_it() {
        let reply = "Plan ready.\n```sugento\n[{\"do\":\"tell\",\"to\":\"lead:web\",\"text\":\"hi\"},{\"do\":\"done\"}]\n```\n";
        let (actions, errors) = parse(reply);
        assert!(errors.is_empty());
        assert_eq!(actions.len(), 2);
        assert_eq!(strip(reply), "Plan ready.");
    }

    #[test]
    fn ids_written_by_an_agent_are_dropped() {
        let reply = "```sugento\n[{\"do\":\"report\",\"text\":\"x\",\"reply_to\":9,\"mail\":3,\"thread\":{\"Card\":1}}]\n```";
        let (actions, errors) = parse(reply);
        assert!(errors.is_empty());
        assert_eq!(actions, [Action::Report { text: "x".into() }]);
    }

    #[test]
    fn a_block_becomes_chips() {
        let reply = "Ok.\n```sugento\n[{\"do\":\"tell\",\"to\":\"lead:web\",\"text\":\"x\"},{\"do\":\"spawn\",\"title\":\"Login page\",\"task\":\"x\"},{\"do\":\"report\",\"text\":\"x\"},{\"do\":\"ask_user\",\"text\":\"x\"},{\"do\":\"done\"},{\"do\":\"nonsense\"}]\n```";
        assert_eq!(
            chips(reply, |_| true),
            [
                "sent to the web team lead",
                "started worker: Login page",
                "sent a report",
                "asked you",
                "done"
            ]
        );
        assert!(chips("No block.", |_| true).is_empty());
    }

    #[test]
    fn reads_a_queued_task() {
        let reply = "```sugento\n[{\"do\":\"queue\",\"title\":\"t\",\"task\":\"do it\",\"issue\":7,\"files\":[\"src/ui.rs\"],\"after\":[5,6]}]\n```";
        let (actions, errors) = parse(reply);
        assert!(errors.is_empty());
        assert_eq!(
            actions,
            vec![Action::Queue {
                title: "t".into(),
                task: "do it".into(),
                issue: 7,
                branch: None,
                model: None,
                files: vec!["src/ui.rs".into()],
                after: vec![5, 6],
            }]
        );
    }

    #[test]
    fn reads_the_issue_actions() {
        let reply = "```sugento\n[{\"do\":\"sub_issue\",\"parent\":5,\"title\":\"Login\",\"labels\":[\"bug\",\"P2 next\"]},{\"do\":\"sub_issue\",\"parent\":5,\"issue\":7},{\"do\":\"set_labels\",\"issue\":7,\"labels\":[\"P1 now\"],\"remove\":[\"P2 next\"]},{\"do\":\"set_labels\",\"labels\":[\"x\"]}]\n```";
        let (actions, errors) = parse(reply);
        assert_eq!((actions.len(), errors.len()), (3, 1));
        assert_eq!(
            actions[0],
            Action::SubIssue {
                parent: 5,
                issue: None,
                title: Some("Login".into()),
                body: String::new(),
                labels: vec!["bug".into(), "P2 next".into()],
            }
        );
        assert_eq!(
            chips(reply, |_| true),
            ["new sub-issue of #5", "put #7 under #5", "labelled #7"]
        );
    }

    #[test]
    fn reads_the_step_actions() {
        let reply = "```sugento\n[{\"do\":\"set_steps\",\"steps\":[{\"title\":\"a\"},{\"title\":\"b\",\"state\":\"doing\"}]},{\"do\":\"update_step\",\"card\":3,\"index\":1,\"state\":\"done\"},{\"do\":\"update_step\",\"index\":-1,\"state\":\"done\"},{\"do\":\"update_step\",\"index\":1,\"state\":\"nope\"}]\n```";
        let (actions, errors) = parse(reply);
        assert_eq!(actions.len(), 2);
        assert_eq!(errors.len(), 2);
        assert!(matches!(&actions[0], Action::SetSteps { card: None, steps } if steps.len() == 2));
        assert_eq!(chips(reply, |_| true), ["set steps", "updated step 1"]);
    }

    #[test]
    fn reads_the_card_actions() {
        let reply = "```sugento\n[{\"do\":\"finish_card\",\"card\":3,\"outcome\":\"cancelled\",\"summary\":\"s\"},{\"do\":\"reopen_card\",\"card\":3,\"reason\":\"r\"},{\"do\":\"finish_card\",\"card\":3,\"outcome\":\"gone\",\"summary\":\"s\"}]\n```";
        let (actions, errors) = parse(reply);
        assert_eq!((actions.len(), errors.len()), (2, 1));
        assert_eq!(
            chips(reply, |_| true),
            ["ended card 3: cancelled", "reopened card 3"]
        );
    }

    #[test]
    fn a_bad_action_does_not_drop_the_others() {
        let reply = "```sugento\n[{\"do\":\"queue\",\"title\":\"a\",\"task\":\"x\",\"issue\":1},{\"do\":\"queue\",\"title\":\"b\",\"task\":\"x\"},{\"do\":\"report\",\"text\":\"r\"}]\n```";
        let (actions, errors) = parse(reply);
        assert_eq!(actions.len(), 2);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].starts_with("Action 2 (`queue`)"));
        assert!(errors[0].contains("issue"));
    }

    #[test]
    fn reads_a_single_object_and_reports_bad_json() {
        let (actions, _) = parse("```sugento\n{\"do\":\"report\",\"text\":\"x\"}\n```");
        assert_eq!(actions, vec![Action::Report { text: "x".into() }]);
        let (actions, errors) = parse("```sugento\n[oops]\n```");
        assert!(actions.is_empty());
        assert_eq!(errors.len(), 1);
    }
}
