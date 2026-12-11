//! What a card thread's own orchestrator chat is told instead of the whole
//! General history: one card's brief and a small brief of the project.
//! Also the decisions list the threads share.

use crate::model::{Project, Thread, Who};

/// Decisions kept, newest last. Older ones fall off.
const KEEP_DECISIONS: usize = 12;
/// Longest decision line, in characters.
const DECISION_CHARS: usize = 160;
/// Longest last report in a brief, in characters.
const REPORT_CHARS: usize = 300;

/// Writes one decision line for the other threads to know. The same line is
/// not written twice in a row.
pub fn decide(project: &mut Project, card: u64, what: &str) {
    let Some(title) = project
        .cards
        .iter()
        .find(|c| c.id == card)
        .map(|c| &c.title)
    else {
        return;
    };
    let title = crate::card_design::clean(title);
    let what = crate::card_design::clean(what);
    if what.is_empty() {
        return;
    }
    let line: String = format!("{title}: {what}")
        .chars()
        .take(DECISION_CHARS)
        .collect();
    if project.decisions.last() == Some(&line) {
        return;
    }
    project.decisions.push(line);
    let extra = project.decisions.len().saturating_sub(KEEP_DECISIONS);
    project.decisions.drain(..extra);
}

/// The small brief every card thread shares: goal, columns with counts, and
/// the decisions so far.
pub fn project_brief(project: &Project) -> String {
    let mut text = format!(
        "Project {}. Open cards by column:",
        crate::quoted(&project.name)
    );
    let mut any = false;
    for column in project.columns.iter().filter(|c| c.shown) {
        let count = project
            .cards
            .iter()
            .filter(|c| !c.is_over() && c.kind == column.kind)
            .count();
        if count > 0 {
            text.push_str(&format!(" {} {count};", column.name));
            any = true;
        }
    }
    if !any {
        text.push_str(" none.");
    }
    if !project.decisions.is_empty() {
        text.push_str("\nDecisions so far:");
        for line in &project.decisions {
            text.push_str(&format!("\n- {line}"));
        }
    }
    text
}

/// The brief of one open card thread: the card, then the project. None when
/// the card is gone or over.
pub fn brief(project: &Project, card: u64) -> Option<String> {
    let found = project
        .cards
        .iter()
        .find(|c| c.id == card && !c.is_over())?;
    let lead = project
        .lead_of(found.repo)
        .map_or("none", |a| a.name.as_str());
    let state = project
        .column_of(found.kind)
        .map_or(found.kind.title(), |c| c.name.as_str());
    let last = project
        .agents
        .iter()
        .find(|a| a.role == crate::model::Role::Chief)
        .and_then(|chief| {
            chief
                .transcript
                .iter()
                .rev()
                .find(|e| e.thread == Thread::Card(card) && matches!(e.who, Who::From(_)))
        })
        .map(|e| crate::card_design::clean(&e.text))
        .map(|t| t.chars().take(REPORT_CHARS).collect::<String>())
        .unwrap_or_default();
    let mut text = format!(
        "[from system] This chat is only about card #{card} (title: {}). State: {}. Lead: `{lead}`. Worker: `worker:{}`.",
        crate::quoted(&found.title),
        crate::card_design::clean(state),
        found.worker,
    );
    if !last.is_empty() {
        text.push_str(&format!(" Last report: {}", crate::quoted(&last)));
    }
    text.push('\n');
    text.push_str(&project_brief(project));
    text.push_str(
        "\nYou do not have the General chat. Talk about other cards or new work belongs in General.",
    );
    Some(text)
}
