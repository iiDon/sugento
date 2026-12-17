//! The away digest: when the user comes back after a while, one short card
//! at the top of General says what changed. It is built from what the app
//! already knows. No agent is asked, so no tokens are spent, and it is not
//! a message to any agent.

use crate::card_design::clean;
use crate::model::{Project, Thread};
use crate::question;
use crate::status::{self, Attention, State};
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
    /// Work that is going on now: only the progress report has these.
    Moving,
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
    /// The lines of the card: what needs the user first, then what is
    /// stuck, then what got done, then what is moving, at most `MOST_LINES`
    /// with the last one saying how many more.
    pub fn shown(&self) -> Vec<Line> {
        let rank = |l: &Line| match l.mark {
            Mark::Waiting => 0,
            Mark::Failed => 1,
            Mark::Done => 2,
            Mark::Moving => 3,
            Mark::More => 4,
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

    /// One short line of counts, such as "2 need you · 1 stuck · 3 done".
    /// Empty kinds are left out.
    pub fn summary(&self) -> String {
        let count = |mark| self.lines.iter().filter(|l| l.mark == mark).count();
        let waiting = count(Mark::Waiting);
        let parts = [
            (
                waiting,
                if waiting == 1 {
                    "needs you"
                } else {
                    "need you"
                },
            ),
            (count(Mark::Failed), "stuck"),
            (count(Mark::Done), "done"),
            (count(Mark::Moving), "moving"),
        ];
        parts
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, word)| format!("{n} {word}"))
            .collect::<Vec<_>>()
            .join(" \u{b7} ")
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
        } else if let Some(ended) = card.marks.ended.as_ref().filter(|_| !card.merged) {
            let line = ended_line(card, ended);
            if line.mark == Mark::Failed {
                failed.push(line);
            } else {
                merged.push(line);
            }
        } else if !card.is_over() {
            let state = status::of_card(project, card);
            if let Some(action) = action(&state) {
                waiting.push(Line {
                    mark: Mark::Waiting,
                    text: format!("Needs you: {}. {action}", name(&card.title)),
                    card: Some(card.id),
                });
            } else if let Some(why) = stuck(&state) {
                failed.push(Line {
                    mark: Mark::Failed,
                    text: format!("Stuck: {}. {why}", name(&card.title)),
                    card: Some(card.id),
                });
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

/// The one thing the user should do about a card in `state`, if it waits
/// for them. Only a real decision counts, as in the needs-you column.
fn action(state: &State) -> Option<&'static str> {
    match state {
        State::NeedsAnswer { yes_no: true, .. } => Some("Answer yes or no"),
        State::NeedsAnswer { .. } => Some("Answer its question"),
        State::LostToUser => Some("Its agent stopped replying: retry or end it"),
        _ => None,
    }
}

/// Why a card is stuck, in one plain sentence, if it is: it failed, ended
/// early, waits out a usage limit, or its agent went quiet.
fn stuck(state: &State) -> Option<String> {
    if matches!(state, State::Lost { .. }) || state.attention() == Some(Attention::Problem) {
        let text = state.text(crate::resume::local_offset());
        let why = text.strip_prefix("Problem: ").unwrap_or(&text);
        let mut why = why.trim_end_matches('.').to_owned();
        if let Some(first) = why.get(..1).map(str::to_uppercase) {
            why.replace_range(..1, &first);
        }
        return Some(why);
    }
    None
}

/// The line of a task its lead ended: done, or given up with its reason.
fn ended_line(card: &crate::model::Card, ended: &crate::card_tools::Ended) -> Line {
    use crate::card_tools::Outcome;
    let title = name(&card.title);
    let why = short(&clean(&ended.summary), TITLE).0;
    let (mark, text) = match ended.outcome {
        Outcome::Success => (Mark::Done, format!("Finished: {title}")),
        Outcome::Cancelled => (Mark::Done, format!("Cancelled: {title}")),
        Outcome::Failed if why.is_empty() => (Mark::Failed, format!("Gave up: {title}")),
        Outcome::Failed => (Mark::Failed, format!("Gave up: {title}. {why}")),
    };
    Line {
        mark,
        text,
        card: Some(card.id),
    }
}

/// What a card is doing now, if it is moving: its live stage ("Testing",
/// "CI 3/5 passed"), a review, or ready to merge. None for a card that is
/// stuck, waits for the user, or has not started.
fn moving(project: &Project, card: &crate::model::Card) -> Option<String> {
    if card.is_over() || card.closed {
        return None;
    }
    let state = status::of_card(project, card);
    if state.attention().is_some() || state.needs_you() {
        return None;
    }
    let live = project
        .agent(card.worker)
        .filter(|a| a.busy)
        .and_then(|a| crate::stage::word(a.stage, card));
    let doing = match state {
        State::Working { step, .. } => live.unwrap_or(step),
        State::ChecksRunning { passed, total } => format!("CI {passed}/{total} passed"),
        State::WaitingForReview => "Waiting for review".to_owned(),
        State::Done { ready: true } => "Ready to merge".to_owned(),
        _ => return None,
    };
    Some(format!("{} ({doing})", name(&card.title)))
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
//
// Each line is one of four kinds, in this order on the card: what needs the
// user (with the one thing to do), what is stuck (with why), what got done
// (merged, finished, cancelled), and what is moving (its live stage from
// `stage::word`, CI counts, review, ready to merge).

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
    // What is moving now. It alone never makes a report: `fresh` did.
    for card in &project.cards {
        if lines.iter().any(|l| l.card == Some(card.id)) {
            continue;
        }
        if let Some(text) = moving(project, card) {
            lines.push(Line {
                mark: Mark::Moving,
                text: format!("Moving: {text}"),
                card: Some(card.id),
            });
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

/// For screenshots of the demo: `project` in Autopilot, with the report
/// it would make if the last one was an hour ago.
pub fn demo(project: &mut Project) -> Option<Digest> {
    project.mode = crate::model::Mode::Autopilot;
    let now = crate::model::now();
    report(project, project.report_minutes, now - 3600, now, None)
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
    fn pr(checks_failed: u32) -> crate::model::PrInfo {
        crate::model::PrInfo {
            number: 77,
            branch: "b".to_owned(),
            state: "OPEN".to_owned(),
            review: String::new(),
            mergeable: "MERGEABLE".to_owned(),
            checks_total: 2,
            checks_passed: 1,
            checks_failed,
        }
    }

    /// Four open cards changed at 2000: merged, asks a yes/no question, has
    /// a failed check, and one testing (not changed). Every worker starts idle.
    fn board() -> Project {
        let mut p = project(true);
        p.cards.retain(|c| !c.is_over());
        assert!(p.cards.len() >= 4, "the demo has four open cards");
        for a in &mut p.agents {
            a.busy = false;
            a.ready = true;
            a.kept.clear();
            a.inbox.clear();
            a.error.clear();
            a.transcript.clear();
            a.stopped_by_user = false;
            a.resume.paused_until = 0;
        }
        for c in &mut p.cards {
            c.updated = 10;
        }
        p.cards[0].merged = true;
        p.cards[0].merged_at = 2000;
        p.cards[0].pr = Some(pr(0));
        p.cards[1].updated = 2000;
        let asker = p.cards[1].worker;
        crate::question::ask(p.agent_mut(asker).unwrap(), 1, "Can I add a cache?", vec![]);
        p.cards[2].updated = 2000;
        p.cards[2].done = true;
        p.cards[2].pr = Some(pr(1));
        p.cards[3].pr = None;
        p.cards[3].done = false;
        let tester = p.cards[3].worker;
        let a = p.agent_mut(tester).unwrap();
        a.busy = true;
        a.activity = "Running cargo test".to_owned();
        a.stage = crate::stage::of(&a.activity);
        p
    }

    fn line_of(d: &Digest, card: u64) -> &Line {
        d.lines
            .iter()
            .find(|l| l.card == Some(card))
            .unwrap_or_else(|| panic!("no line for card {card}: {:?}", d.lines))
    }

    #[test]
    fn a_report_says_done_moving_stuck_and_needs_you_from_the_board() {
        let p = board();
        let d = report(&p, 60, 1000, 1000 + 3600, None).unwrap();
        let ids: Vec<u64> = p.cards.iter().take(4).map(|c| c.id).collect();
        let done = line_of(&d, ids[0]);
        assert_eq!(done.mark, Mark::Done);
        assert!(done.text.starts_with("Merged: ") && done.text.ends_with("(#77)"));
        // One action for the user, with how long it has waited.
        let ask = line_of(&d, ids[1]);
        assert_eq!(ask.mark, Mark::Waiting);
        assert!(ask.text.contains(". Answer yes or no"), "{}", ask.text);
        assert!(ask.text.contains("(since "), "{}", ask.text);
        // Stuck, and why, without the "Problem:" prefix.
        let stuck = line_of(&d, ids[2]);
        assert_eq!(stuck.mark, Mark::Failed);
        assert!(
            stuck.text.starts_with("Stuck: ")
                && stuck.text.ends_with(". A check failed on the pull request"),
            "{}",
            stuck.text
        );
        // Moving, with the live stage of its worker.
        let moving = line_of(&d, ids[3]);
        assert_eq!(moving.mark, Mark::Moving);
        assert!(moving.text.ends_with("(Testing)"), "{}", moving.text);
        // The user's line comes first; moving comes after what got done.
        let shown = d.shown();
        assert_eq!(shown[0].mark, Mark::Waiting);
        let rank = |m| shown.iter().position(|l| l.mark == m);
        if let (Some(done), Some(moving)) = (rank(Mark::Done), rank(Mark::Moving)) {
            assert!(done < moving);
        }
    }

    #[test]
    fn moving_work_alone_makes_no_report() {
        let mut p = board();
        // Nothing changed after the last report; one card is still testing.
        for c in &mut p.cards {
            c.updated = 10;
            c.merged_at = c.merged_at.min(10);
        }
        let asker = p.cards[1].worker;
        if let Some(a) = p.agent_mut(asker) {
            a.transcript.clear();
        }
        assert!(report(&p, 60, 1000, 1000 + 3600, None).is_none());
    }

    #[test]
    fn nothing_running_makes_no_report() {
        let mut p = board();
        p.agents.iter_mut().for_each(|a| a.busy = false);
        assert!(report(&p, 60, 1000, 1000 + 99_999, None).is_none());
    }

    #[test]
    fn an_ended_task_is_done_or_given_up_with_its_reason() {
        use crate::card_tools::{Ended, Outcome};
        let mut p = board();
        let end = |outcome, summary: &str| Ended {
            outcome,
            summary: summary.to_owned(),
            column: 0,
            cancelled_issue: false,
        };
        p.cards[2].pr = None;
        p.cards[2].marks.ended = Some(end(Outcome::Failed, "The API has no such field."));
        p.cards[3].updated = 2000;
        p.cards[3].marks.ended = Some(end(Outcome::Success, "Shipped."));
        let d = build(&p, 1000).unwrap();
        let gave_up = line_of(&d, p.cards[2].id);
        assert_eq!(gave_up.mark, Mark::Failed);
        assert!(gave_up.text.starts_with("Gave up: "), "{}", gave_up.text);
        assert!(gave_up.text.ends_with("The API has no such field."));
        let finished = line_of(&d, p.cards[3].id);
        assert_eq!(finished.mark, Mark::Done);
        assert!(finished.text.starts_with("Finished: "));
    }

    #[test]
    fn the_summary_counts_each_kind_and_skips_empty_ones() {
        let line = |mark| Line {
            mark,
            text: String::new(),
            card: None,
        };
        let d = Digest {
            lines: vec![
                line(Mark::Waiting),
                line(Mark::Done),
                line(Mark::Done),
                line(Mark::Moving),
            ],
        };
        assert_eq!(d.summary(), "1 needs you \u{b7} 2 done \u{b7} 1 moving");
        let d = Digest {
            lines: vec![line(Mark::Waiting), line(Mark::Waiting), line(Mark::Failed)],
        };
        assert_eq!(d.summary(), "2 need you \u{b7} 1 stuck");
    }
}
