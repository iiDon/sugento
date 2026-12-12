//! The away digest: when the user comes back after a while, one short card
//! at the top of General says what changed. It is built from what the app
//! already knows. No agent is asked, so no tokens are spent, and it is not
//! a message to any agent.

use crate::model::{Project, Thread};
use crate::question;
use crate::status::{self, Attention};
use crate::status_card::{TITLE, short};

/// No input for this many seconds counts as being away.
pub const AWAY: u64 = 15 * 60;
/// The most lines the card holds, with the "and more" line.
pub const MOST_LINES: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Done,
    Waiting,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub mark: Mark,
    pub text: String,
    /// The card the line is about; the line opens it.
    pub card: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Digest {
    pub lines: Vec<Line>,
}

/// Was the user away between `last` and `now`? 0 means never seen: no digest.
pub fn away(last: u64, now: u64) -> bool {
    last > 0 && now.saturating_sub(last) >= AWAY
}

fn name(title: &str) -> String {
    short(title, TITLE).0
}

/// What changed in `project` after `since` (unix seconds). None if nothing.
pub fn build(project: &Project, since: u64) -> Option<Digest> {
    let mut waiting = Vec::new();
    let mut failed = Vec::new();
    let mut merged = Vec::new();
    for card in project.cards.iter().filter(|c| c.updated > since) {
        if card.merged && !card.closed {
            let link = card
                .pr
                .as_ref()
                .map(|pr| format!(" (#{})", pr.number))
                .unwrap_or_default();
            merged.push(Line {
                mark: Mark::Done,
                text: format!("Merged: {}{link}", name(&card.title)),
                card: Some(card.id),
            });
        } else if !card.is_over() {
            let state = status::of_card(project, card);
            match state.attention() {
                Some(Attention::NeedsYou) => waiting.push(Line {
                    mark: Mark::Waiting,
                    text: format!("Waiting for you: {}", name(&card.title)),
                    card: Some(card.id),
                }),
                Some(Attention::Problem) => failed.push(Line {
                    mark: Mark::Failed,
                    text: format!("{}: {}", name(&card.title), state.text(0)),
                    card: Some(card.id),
                }),
                _ => {}
            }
        }
    }
    // A question the orchestrator asked in General, or for a card that has no
    // line yet.
    if let Some(chief) = project.chief()
        && let Some((entry, _)) = question::pending(chief)
        && entry.at > since
    {
        let card = match project.home(entry.thread) {
            Thread::Card(id) => Some(id),
            Thread::General => None,
        };
        if card.is_none_or(|id| waiting.iter().all(|l| l.card != Some(id))) {
            waiting.push(Line {
                mark: Mark::Waiting,
                text: "A question is waiting for your answer".to_owned(),
                card,
            });
        }
    }
    let mut lines: Vec<Line> = waiting.into_iter().chain(failed).chain(merged).collect();
    if lines.len() > MOST_LINES {
        let more = lines.len() - (MOST_LINES - 1);
        lines.truncate(MOST_LINES - 1);
        lines.push(Line {
            mark: Mark::Done,
            text: format!("and {more} more"),
            card: None,
        });
    }
    (!lines.is_empty()).then_some(Digest { lines })
}

/// The digest of every project, by project key.
pub fn build_all(projects: &[Project], since: u64) -> Vec<(u64, Digest)> {
    projects
        .iter()
        .filter_map(|p| Some((p.key, build(p, since)?)))
        .collect()
}
