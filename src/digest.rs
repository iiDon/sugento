//! The away digest: when the user comes back after a while, one short card
//! at the top of General says what changed. It is built from what the app
//! already knows. No agent is asked, so no tokens are spent, and it is not
//! a message to any agent.

use crate::card_design::clean;
use crate::model::{Card, Project, Thread};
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
    /// The plain, short title of the task the line is about ("Orchestrator"
    /// for a question that is not about a task). Empty on the "more" line.
    pub title: String,
    /// The card the line is about; the line opens it.
    pub card: Option<u64>,
    /// A question from the orchestrator opens its thread, not the worker.
    pub thread: Option<Thread>,
    /// Unix time of the event, independent of edits to the card.
    pub(crate) at: u64,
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
                title: String::new(),
                card: None,
                thread: None,
                at: 0,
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

// Titles, failure messages and summaries can contain agent addresses.
fn plain(text: &str) -> String {
    clean(text)
        .split_whitespace()
        .map(|word| {
            let token = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
            if token == "needs_user" {
                word.replace(token, "needs your input")
            } else if token.starts_with("worker:") || token.starts_with("lead:") {
                word.replace(token, &crate::words::agent(token))
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn name(title: &str) -> String {
    short(&plain(title), TITLE).0
}

impl Line {
    /// What the line says after its kind and title: the one thing to do for
    /// a "needs you" line ("Choose an option in chat"), the reason for a
    /// "stuck" one. Empty when it says nothing more.
    pub fn what(&self) -> &str {
        let head = format!("{}. ", self.title);
        self.text.split_once(&head).map_or("", |(_, rest)| rest)
    }

    /// Render elapsed time when the card is drawn, even hours after delivery.
    pub fn label(&self, now: u64) -> String {
        let seconds = now.saturating_sub(self.at);
        if self.mark == Mark::Waiting && self.at > 0 && seconds >= 60 {
            let elapsed = if seconds >= 86_400 {
                format!("{}d", seconds / 86_400)
            } else {
                crate::metrics::span(seconds)
            };
            format!("{} (waiting {elapsed})", self.text)
        } else {
            self.text.clone()
        }
    }
}

/// What changed in `project` after `since` (unix seconds). None if nothing.
pub fn build(project: &Project, since: u64) -> Option<Digest> {
    let lines = changes(project, crate::model::now(), since, None, false);
    (!lines.is_empty()).then_some(Digest { lines })
}

fn changes(
    project: &Project,
    now: u64,
    since: u64,
    old: Option<&Digest>,
    report: bool,
) -> Vec<Line> {
    let mut lines = Vec::new();
    // Most of a long-running board can be archived tasks. Skip their text
    // entirely unless they are new or in the undismissed digest.
    let skip = |card: &Card, at: u64| {
        card.is_over()
            && at <= since
            && !old.is_some_and(|d| d.lines.iter().any(|l| l.card == Some(card.id)))
    };
    // The away digest is a list of changes. A periodic report also includes
    // ongoing work, even when it started before the previous report.
    walk(project, now, report, skip, |line, ongoing| {
        if line.at <= now
            && (line.at > since
                || (report && ongoing)
                || old.is_some_and(|d| d.lines.contains(&line)))
        {
            lines.push(line);
        }
    });
    lines
}

/// What needs the user right now, the longest wait first, then what is
/// stuck in board order: the same lines the digest and the progress report
/// would show. Unlike those, it is not a list of changes: a question asked a day ago still counts. Tasks that are over
/// (merged, finished or given up) are left out, as nothing can be done there.
///
/// The status strip above the chat lists exactly these.
pub fn attention(project: &Project, now: u64) -> Vec<Line> {
    let mut lines = Vec::new();
    walk(
        project,
        now,
        false,
        |card, _| card.is_over(),
        |line, _| {
            if matches!(line.mark, Mark::Waiting | Mark::Failed) {
                lines.push(line);
            }
        },
    );
    // The digest visits the orchestrator first. Ctrl+J visits cards first
    // for equal waits. Keep that tie-break here and board order for stuck tasks.
    lines.sort_by_key(|line| (line.mark != Mark::Waiting, line.thread.is_some()));
    let waiting = lines.iter().take_while(|l| l.mark == Mark::Waiting).count();
    longest_wait_first(&mut lines[..waiting], |line| line.at);
    lines
}

/// The one order of what waits for the user: the longest wait first, by
/// the time `at` gives (when the question was asked, as this digest dates
/// it). Stable, so equal waits keep the board's order. Ctrl+J, the command
/// palette (#464) and the status strip above the chat (#459) all use it.
pub fn longest_wait_first<T>(items: &mut [T], at: impl Fn(&T) -> u64) {
    items.sort_by_key(at);
}

/// One line for the orchestrator's open question and for each card that has
/// something to say, given to `add` with whether the work still goes on.
/// Cards for which `skip` (with the card's time) is true are not looked at.
fn walk(
    project: &Project,
    now: u64,
    report: bool,
    skip: impl Fn(&Card, u64) -> bool,
    mut add: impl FnMut(Line, bool),
) {
    let chief = project
        .chief()
        .and_then(question::pending)
        .filter(|(entry, _)| entry.at <= now);
    let thread = chief.map(|(entry, _)| project.home(entry.thread));
    if let (Some((entry, question)), Some(thread)) = (chief, thread) {
        let card = match thread {
            Thread::Card(id) => project.cards.iter().find(|c| c.id == id),
            Thread::General => None,
        };
        let title = card.map_or_else(|| "Orchestrator".to_owned(), |c| name(&c.title));
        let action = answer(question::text(entry), question);
        add(
            Line {
                mark: Mark::Waiting,
                text: format!("Needs you: {title}. {action}"),
                title,
                card: card.map(|c| c.id),
                thread: Some(thread),
                at: entry.at,
            },
            true,
        );
    }
    for card in &project.cards {
        // A question in the card's thread wins over a failure on that card.
        if card.closed || thread == Some(Thread::Card(card.id)) {
            continue;
        }
        let at = if card.merged {
            merge_time(card)
        } else {
            card.updated
        };
        if skip(card, at) {
            continue;
        }
        let title = name(&card.title);
        let mut line = Line {
            mark: Mark::Done,
            text: String::new(),
            title: title.clone(),
            card: Some(card.id),
            thread: None,
            at,
        };
        if card.merged {
            let link = card
                .pr
                .as_ref()
                .map(|pr| format!(" (#{})", pr.number))
                .unwrap_or_default();
            line.text = format!("Merged: {title}{link}");
        } else if let Some(ended) = &card.marks.ended {
            (line.mark, line.text) = ended_line(card, ended);
        } else {
            let state = status::of_card_at(project, card, now);
            if let Some((action, at)) = action(project, card, &state) {
                line.mark = Mark::Waiting;
                line.text = format!("Needs you: {title}. {action}");
                if at > 0 {
                    line.at = at;
                }
            } else if let Some(why) = stuck(&state) {
                line.mark = Mark::Failed;
                line.text = format!("Stuck: {title}. {why}");
                if let State::WaitingFor { since, .. } = state
                    && since > 0
                {
                    line.at = since;
                }
            } else if matches!(state, State::Done { ready: false }) {
                line.text = format!("Finished: {title}");
            } else if report && let Some(text) = moving(project, card, state) {
                line.mark = Mark::Moving;
                line.text = format!("Moving: {text}");
            } else {
                continue;
            }
        }
        let ongoing = !card.is_over() && line.mark != Mark::Done;
        add(line, ongoing);
    }
}

fn answer(text: &str, question: &question::Question) -> &'static str {
    if !question.options.is_empty() {
        "Choose an option in chat"
    } else if !question::choices(text, &[]).is_empty() {
        "Choose Allow or Deny"
    } else {
        "Answer in chat"
    }
}

/// What the user is asked to do on a card that waits for them, and since when.
/// The command palette and Ctrl+J use it too, so they say the same.
pub(crate) fn action(project: &Project, card: &Card, state: &State) -> Option<(&'static str, u64)> {
    match state {
        State::NeedsAnswer { question, .. } => Some(
            question::pending(project.agent(card.worker)?)
                .map(|(entry, open)| (answer(question, open), entry.at))
                .unwrap_or(("Answer in chat", card.updated)),
        ),
        State::LostToUser => Some((
            "No reply to reminders. Write to the worker in chat",
            project.agent(card.worker)?.resume.told_at,
        )),
        _ => None,
    }
}

/// Why a card is stuck, in one plain sentence, if it is: it failed, ended
/// early, waits out a usage limit, or its agent went quiet.
fn stuck(state: &State) -> Option<String> {
    if let State::WaitingFor { name, .. } = state {
        return Some(format!("Waiting for {}", crate::words::agent(name)));
    }
    if matches!(state, State::Lost { .. }) {
        return Some("No reply to reminders".to_owned());
    }
    if state.attention() == Some(Attention::Problem) {
        let text = state.text(crate::resume::local_offset());
        let why = text.strip_prefix("Problem: ").unwrap_or(&text);
        let mut why = plain(why.trim_end_matches('.'));
        if let Some(first) = why.get(..1).map(str::to_uppercase) {
            why.replace_range(..1, &first);
        }
        return Some(why);
    }
    None
}

/// The line of a task its lead ended: done, or given up with its reason.
fn ended_line(card: &Card, ended: &crate::card_tools::Ended) -> (Mark, String) {
    use crate::card_tools::Outcome;
    let title = name(&card.title);
    let why = name(&ended.summary);
    match ended.outcome {
        Outcome::Success => (Mark::Done, format!("Finished: {title}")),
        Outcome::Cancelled => (Mark::Done, format!("Cancelled: {title}")),
        Outcome::Failed if why.is_empty() => (Mark::Failed, format!("Gave up: {title}")),
        Outcome::Failed => (Mark::Failed, format!("Gave up: {title}. {why}")),
    }
}

/// What a card is doing now, if it is moving: its live stage ("Testing",
/// "CI 3/5 passed"), a review, or ready to merge. None for a card that is
/// stuck, waits for the user, or has not started.
fn moving(project: &Project, card: &Card, state: State) -> Option<String> {
    let live = project
        .agent(card.worker)
        .filter(|a| a.busy)
        .and_then(|a| crate::stage::word(a.stage, card));
    let doing = match state {
        State::Working { step, .. } => live.unwrap_or_else(|| plain(&step)),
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
        let digest = match old.iter().find(|(key, _)| *key == project.key) {
            None => build(project, since),
            Some((_, old)) => {
                let lines = changes(project, crate::model::now(), since, Some(old), false);
                (!lines.is_empty()).then_some(Digest { lines })
            }
        };
        if let Some(digest) = digest {
            out.push((project.key, digest));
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

fn merge_time(card: &Card) -> u64 {
    if card.merged_at > 0 {
        card.merged_at
    } else {
        card.updated
    }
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
    let milestone = project.cards.iter().any(|card| {
        let at = merge_time(card);
        card.merged && !card.closed && at > since && at <= now
    });
    if !should_report(Facts { milestone, ..base }, now) {
        return None;
    }
    let lines = changes(project, now, since, old, true);
    if !lines
        .iter()
        .any(|line| line.mark != Mark::Moving && line.at > since)
    {
        return None;
    }
    Some(Digest { lines })
}

/// For screenshots of the demo: `project` in Autopilot, with the report
/// it would make if the last one was an hour ago.
pub fn demo(project: &mut Project) -> Option<Digest> {
    project.mode = crate::model::Mode::Autopilot;
    let now = crate::model::now();
    // Demo cards dated in the future are pinned there to prevent demo moves.
    let mut sample = project.clone();
    for card in &mut sample.cards {
        card.updated = card.updated.min(now);
    }
    report(&sample, sample.report_minutes, now - 3600, now, None)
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

    #[test]
    fn an_older_project_defaults_to_hourly_reports() {
        let mut saved = serde_json::to_value(project(true)).unwrap();
        saved.as_object_mut().unwrap().remove("report_minutes");
        let restored: Project = serde_json::from_value(saved).unwrap();
        assert_eq!(restored.report_minutes, 60);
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
        p.cards[0].merged_at = 1200;
        p.cards[0].updated = 1200;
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
        p.cards[1].merged_at = 8000;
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
        p.cards.truncate(4);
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
        let worker = p.agent_mut(asker).unwrap();
        worker.needs_user = true;
        question::ask(worker, 1, "Can I add a cache?", vec![]);
        worker.transcript.last_mut().unwrap().at = 2000;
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
        assert!(ask.text.ends_with(". Choose Allow or Deny"), "{}", ask.text);
        assert!(ask.label(4600).ends_with("(waiting 43m)"));
        assert!(ask.label(9200).ends_with("(waiting 2h 00m)"));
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
    fn a_thread_question_wins_over_a_failed_check_and_opens_the_right_chat() {
        let mut p = board();
        let id = p.cards[2].id;
        let chief = p.chief().unwrap().id;
        let a = p.agent_mut(chief).unwrap();
        question::ask(a, 9, "Can I proceed?", vec!["Later".into(), "Now".into()]);
        let entry = a.transcript.last_mut().unwrap();
        entry.thread = Thread::Card(id);
        entry.at = 1800;
        let d = report(&p, 60, 1000, 4600, None).unwrap();
        assert_eq!(d.lines.iter().filter(|l| l.card == Some(id)).count(), 1);
        let line = line_of(&d, id);
        assert_eq!(line.thread, Some(Thread::Card(id)));
        assert_eq!(line.mark, Mark::Waiting);
        assert!(line.text.ends_with("Choose an option in chat"));
        assert_eq!(line.at, 1800);
    }

    #[test]
    fn the_question_clock_survives_card_edits_and_does_not_repeat() {
        let mut p = board();
        p.cards[0].merged_at = 10;
        p.cards[1].updated = 10;
        p.cards[2].updated = 10;
        let d = report(&p, 60, 1900, 5500, None).unwrap();
        assert_eq!(line_of(&d, p.cards[1].id).at, 2000);
        p.cards[1].updated = 6000;
        assert!(report(&p, 60, 5500, 9100, Some(&d)).is_none());
        p.cards[0].merged_at = 9500;
        assert!(report(&p, 60, 5500, 9100, None).is_none());
    }

    #[test]
    fn an_escalation_asks_for_a_message_and_starts_the_wait_clock() {
        let mut p = board();
        let card = &mut p.cards[2];
        card.done = false;
        card.finished = Some(false);
        card.pr = None;
        let (id, worker) = (card.id, card.worker);
        let a = p.agent_mut(worker).unwrap();
        a.resume.lost = true;
        a.resume.escalated = 2;
        a.resume.told_at = 3000;
        let d = report(&p, 60, 2500, 6100, None).unwrap();
        let line = line_of(&d, id);
        assert_eq!(line.at, 3000);
        assert!(line.text.ends_with("Write to the worker in chat"));
    }

    #[test]
    fn ending_is_not_a_merge_and_reopening_replaces_an_old_completion() {
        let mut p = board();
        p.cards[0].merged_at = 20;
        p.cards[2].marks.ended = Some(crate::card_tools::Ended {
            outcome: crate::card_tools::Outcome::Cancelled,
            summary: "Cancelled".into(),
            column: 0,
            cancelled_issue: false,
        });
        assert!(report(&p, 60, 1000, 2000, None).is_none());
        let old = report(&p, 60, 1000, 4600, None).unwrap();
        let id = p.cards[2].id;
        assert_eq!(line_of(&old, id).mark, Mark::Done);
        p.cards[2].marks.ended = None;
        p.cards[2].updated = 6000;
        let away = update_all(&[p.clone()], 4600, vec![(p.key, old.clone())]);
        let next = report(&p, 60, 4600, 8200, Some(&old)).unwrap();
        for d in [&away[0].1, &next] {
            assert_eq!(d.lines.iter().filter(|l| l.card == Some(id)).count(), 1);
            assert_eq!(line_of(d, id).mark, Mark::Failed);
        }
    }

    #[test]
    fn an_overflow_keeps_decisions_ahead_of_moving_lines() {
        let mut p = board();
        p.cards[1].title = "worker:45 needs_user".into();
        let mut d = report(&p, 60, 1000, 4600, None).unwrap();
        let moving = line_of(&d, p.cards[3].id).clone();
        d.lines.splice(0..0, vec![moving; MOST_LINES]);
        let shown = d.shown();
        assert_eq!(shown.len(), MOST_LINES);
        assert_eq!(shown.last().unwrap().mark, Mark::More);
        assert_eq!(shown[0].mark, Mark::Waiting);
        assert!(shown[0].text.contains("Worker 45 needs your input"));
        assert!(shown.iter().any(|l| l.mark == Mark::Moving));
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
            title: String::new(),
            card: None,
            thread: None,
            at: 0,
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
