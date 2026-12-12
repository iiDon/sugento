//! The away digest: when the user comes back after a while, one short card
//! at the top of General says what changed. It is built from what the app
//! already knows. No agent is asked, so no tokens are spent, and it is not
//! a message to any agent.

use crate::card_design::clean;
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
    /// The "and N more" line.
    More,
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
    /// Every line, not cut. `shown` is what the card draws.
    pub lines: Vec<Line>,
}

impl Digest {
    /// The lines of the card: waiting first, then failed, then merged, at
    /// most `MOST_LINES` with the last one saying how many more.
    pub fn shown(&self) -> Vec<Line> {
        let rank = |l: &Line| match l.mark {
            Mark::Waiting => 0,
            Mark::Failed => 1,
            _ => 2,
        };
        let mut lines = self.lines.clone();
        lines.sort_by_key(rank);
        if lines.len() > MOST_LINES {
            let more = lines.len() - (MOST_LINES - 1);
            lines.truncate(MOST_LINES - 1);
            lines.push(Line {
                mark: Mark::More,
                text: format!("and {more} more"),
                card: None,
            });
        }
        lines
    }
}

/// Was the user away between `last` and `now`? 0 means never seen: no digest.
pub fn away(last: u64, now: u64) -> bool {
    last > 0 && now.saturating_sub(last) >= AWAY
}

fn name(title: &str) -> String {
    short(&clean(title), TITLE).0
}

/// What changed in `project` after `since` (unix seconds). None if nothing.
pub fn build(project: &Project, since: u64) -> Option<Digest> {
    let mut waiting = Vec::new();
    let mut failed = Vec::new();
    let mut merged = Vec::new();
    for card in &project.cards {
        // A merged card counts from its merge time, not from a later edit.
        let changed = if card.merged && card.merged_at > 0 {
            card.merged_at
        } else {
            card.updated
        };
        if changed <= since {
            continue;
        }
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
    let lines: Vec<Line> = waiting.into_iter().chain(failed).chain(merged).collect();
    (!lines.is_empty()).then_some(Digest { lines })
}

/// The digests after the user came back: what changed since `since` is added
/// to a digest that is not dismissed yet. An old "waiting" or "failed" line
/// stays only while it is still true.
pub fn update_all(projects: &[Project], since: u64, old: Vec<(u64, Digest)>) -> Vec<(u64, Digest)> {
    let mut out = Vec::new();
    for project in projects {
        let new = build(project, since);
        let kept = old
            .iter()
            .find(|(key, _)| *key == project.key)
            .map(|(_, d)| {
                let now_true = build(project, 0).map(|d| d.lines).unwrap_or_default();
                let mut kept = d.lines.clone();
                kept.retain(|l| {
                    l.mark == Mark::Done
                        || now_true
                            .iter()
                            .any(|n| n.mark == l.mark && n.card == l.card && n.text == l.text)
                });
                kept
            });
        let mut lines = kept.unwrap_or_default();
        for line in new.into_iter().flat_map(|d| d.lines) {
            let same = |l: &Line| match line.card {
                Some(_) => l.card == line.card && l.mark == line.mark,
                None => l.card.is_none() && l.text == line.text,
            };
            lines.retain(|l| !same(l));
            lines.push(line);
        }
        if !lines.is_empty() {
            out.push((project.key, Digest { lines }));
        }
    }
    out
}
