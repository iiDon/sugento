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

// ---- the periodic progress report (#62) ----
//
// Built by the app from board facts with `build`; it never asks an agent, so
// a report costs no tokens, and it never starts, restarts or messages any
// agent. A stop or cancel by the user is therefore never undone by it.

/// The default minutes between reports. 0 turns them off.
pub const DEFAULT_REPORT_MINUTES: u32 = 60;
/// After a report, a milestone (a merge) may report again only after this
/// many seconds, so a batch of merges makes one report.
pub const MILESTONE_GAP: u64 = 5 * 60;

pub fn default_report_minutes() -> u32 {
    DEFAULT_REPORT_MINUTES
}

/// What the app knows about a project when it asks "report now?".
#[derive(Clone, Copy, Debug)]
pub struct Facts {
    pub autopilot: bool,
    pub minutes: u32,
    /// Unix seconds of the last report. 0: none yet.
    pub last: u64,
    /// Some agent of the project is working.
    pub running: bool,
    /// Something changed on the board after `last`.
    pub changed: bool,
    /// A card was merged after `last`.
    pub milestone: bool,
}

/// Should a progress report be made now? Pure: no clock, no timer.
pub fn should_report(f: Facts, now: u64) -> bool {
    if !f.autopilot || f.minutes == 0 || !f.running || !f.changed || f.last == 0 {
        return false;
    }
    let gap = now.saturating_sub(f.last);
    let every = u64::from(f.minutes) * 60;
    gap >= every || (f.milestone && gap >= MILESTONE_GAP.min(every))
}

/// True when any agent of `project` is working now.
pub fn running(project: &Project) -> bool {
    project.agents.iter().any(|a| a.busy)
}

/// The report of `project` since `since`, if one is due. `old` is the report
/// the user has not dismissed yet: its "Merged" lines are kept. The cheap
/// gates run first, so the board is walked only when a report is possible.
pub fn report(
    project: &Project,
    minutes: u32,
    since: u64,
    now: u64,
    old: Option<&Digest>,
) -> Option<Digest> {
    let base = Facts {
        autopilot: project.mode == crate::model::Mode::Autopilot,
        minutes,
        last: since,
        running: running(project),
        changed: true,
        milestone: true,
    };
    // Not even the earliest case (a milestone) is due: do not look at cards.
    if !should_report(base, now) {
        return None;
    }
    let fresh = build(project, since)?;
    let milestone = fresh.lines.iter().any(|l| l.mark == Mark::Done);
    if !should_report(Facts { milestone, ..base }, now) {
        return None;
    }
    let mut lines = fresh.lines;
    // A card that still waits for the user is always listed, with how long.
    for line in build(project, 0).into_iter().flat_map(|d| d.lines) {
        if line.mark == Mark::Waiting && !lines.iter().any(|l| l.card == line.card) {
            lines.push(line);
        }
    }
    for line in &mut lines {
        if line.mark != Mark::Waiting {
            continue;
        }
        if let Some(card) = line
            .card
            .and_then(|id| project.cards.iter().find(|c| c.id == id))
            && card.updated > 0
        {
            line.text = format!("{} (since {})", line.text, crate::model::ago(card.updated));
        }
    }
    // What was merged and not yet seen stays, within the cap `shown` applies.
    for line in old.into_iter().flat_map(|d| d.lines.iter()) {
        if line.mark == Mark::Done && !lines.iter().any(|l| l.card == line.card) {
            lines.push(line.clone());
        }
    }
    Some(Digest { lines })
}

#[cfg(test)]
mod report_tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            autopilot: true,
            minutes: 60,
            last: 1000,
            running: true,
            changed: true,
            milestone: false,
        }
    }

    #[test]
    fn reports_after_the_interval() {
        assert!(!should_report(facts(), 1000 + 3599));
        assert!(should_report(facts(), 1000 + 3600));
    }

    #[test]
    fn only_in_autopilot() {
        let f = Facts {
            autopilot: false,
            ..facts()
        };
        assert!(!should_report(f, 1000 + 99_999));
    }

    #[test]
    fn zero_minutes_is_off() {
        let f = Facts {
            minutes: 0,
            ..facts()
        };
        assert!(!should_report(f, 1000 + 99_999));
    }

    #[test]
    fn nothing_running_or_nothing_changed_is_quiet() {
        let f = Facts {
            running: false,
            ..facts()
        };
        assert!(!should_report(f, 1000 + 99_999));
        let f = Facts {
            changed: false,
            ..facts()
        };
        assert!(!should_report(f, 1000 + 99_999));
    }

    #[test]
    fn never_reports_before_a_start_time() {
        let f = Facts { last: 0, ..facts() };
        assert!(!should_report(f, 99_999));
    }

    #[test]
    fn a_milestone_reports_early_but_not_at_once() {
        let f = Facts {
            milestone: true,
            ..facts()
        };
        assert!(!should_report(f, 1000 + MILESTONE_GAP - 1));
        assert!(should_report(f, 1000 + MILESTONE_GAP));
    }

    #[test]
    fn a_short_interval_wins_over_the_milestone_gap() {
        let f = Facts {
            milestone: true,
            minutes: 1,
            ..facts()
        };
        assert!(should_report(f, 1000 + 60));
    }

    fn project(autopilot: bool) -> Project {
        let mut app = crate::demo::state().projects.remove(0);
        if autopilot {
            app.mode = crate::model::Mode::Autopilot;
        }
        app
    }

    #[test]
    fn the_clock_going_backwards_is_quiet() {
        assert!(!should_report(facts(), 500));
        assert!(!should_report(facts(), 0));
    }

    #[test]
    fn a_long_sleep_is_one_report() {
        // A gap of many intervals is still one yes; the caller then sets
        // `last` to now, so the next check is quiet.
        let f = facts();
        assert!(should_report(f, 1000 + 50 * 3600));
        let after = Facts {
            last: 1000 + 50 * 3600,
            ..f
        };
        assert!(!should_report(after, 1000 + 50 * 3600 + 60));
    }

    #[test]
    fn a_merge_makes_a_report_through_report() {
        let mut p = project(true);
        p.agents.iter_mut().for_each(|a| a.busy = true);
        p.cards.retain(|c| !c.is_over());
        for c in &mut p.cards {
            c.updated = 10;
        }
        p.cards[0].merged = true;
        p.cards[0].merged_at = 2000;
        p.cards[0].updated = 2000;
        // Before the milestone gap: nothing. After it: a report with the merge.
        assert!(report(&p, 60, 1000, 1000 + MILESTONE_GAP - 1, None).is_none());
        let d = report(&p, 60, 1000, 1000 + MILESTONE_GAP, None).unwrap();
        assert!(d.lines.iter().any(|l| l.mark == Mark::Done));
        // Ask me: quiet.
        p.mode = crate::model::Mode::AskMe;
        assert!(report(&p, 60, 1000, 1000 + 99_999, None).is_none());
    }

    #[test]
    fn an_undismissed_report_keeps_its_merged_lines() {
        let mut p = project(true);
        p.agents.iter_mut().for_each(|a| a.busy = true);
        p.cards.retain(|c| !c.is_over());
        for c in &mut p.cards {
            c.updated = 10;
        }
        p.cards[0].merged = true;
        p.cards[0].merged_at = 2000;
        let first = report(&p, 60, 1000, 1000 + 3600, None).unwrap();
        p.cards[1].merged = true;
        p.cards[1].merged_at = 9000;
        let second = report(&p, 60, 5000, 5000 + 3600, Some(&first)).unwrap();
        let done = |d: &Digest| d.lines.iter().filter(|l| l.mark == Mark::Done).count();
        assert_eq!(done(&second), 2);
    }
}
