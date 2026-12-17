//! How a worker's message to a team lead is handled, so it never waits
//! behind a busy lead.
//!
//! - A question cuts the lead's running step, the way a message from the user
//!   does, and the lead reads it next.
//! - Routine news (finished, pull request open, checks green) starts no turn
//!   for the lead at all: the app reviews and merges the pull request itself
//!   and tells the lead when it merges, fails or has no pull request. The lead
//!   reads the news with its next turn.
//! - Everything else waits in the lead's inbox and starts a turn when the
//!   lead is free, as before. A `report` does too: it is important by
//!   definition ("failed:", blocked) and may be the only end of a task
//!   without a pull request.
//!
//! Only worker-to-lead mail is routed here; every other message keeps its
//! old way.
//!
//! A question also goes ahead of the other mail in the lead's inbox, so a
//! lead whose step cannot be cut (no live process, as on Gemini) reads it
//! first when the step ends. Once a second the app looks again at every busy
//! lead (`pause`): a question that came while an earlier cut was still open
//! cuts the new step, and a step that has run for ten minutes is cut when
//! mail waits, so a long step never keeps everything else waiting.

use crate::model::Role;

/// A lead step that has run this long (in seconds) is cut at a safe point
/// when mail waits for it.
pub const LONG_STEP: u64 = 10 * 60;

/// Why a busy lead's running step is cut on the tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pause {
    /// A worker's question waits in its inbox.
    Question,
    /// The step ran for `LONG_STEP` and other mail waits.
    LongStep,
}

/// Should the running step of a busy agent with `role` be cut now? `ran`:
/// seconds since the step started. `waiting`: its inbox, one entry per
/// message, true when the message is a worker's question. Only leads are
/// cut, and only for mail that is still unread: mail the step already took
/// (as its prompt or with `check_mail`) is not in the inbox, so it is never
/// answered twice.
pub fn pause(role: &Role, ran: u64, waiting: impl IntoIterator<Item = bool>) -> Option<Pause> {
    if !matches!(role, Role::Lead { .. }) {
        return None;
    }
    let mut mail = false;
    for question in waiting {
        if question {
            return Some(Pause::Question);
        }
        mail = true;
    }
    (mail && ran >= LONG_STEP).then_some(Pause::LongStep)
}

/// Is this inbox line (`[from name] text`) a worker's question? `worker`
/// tells whether `name` belongs to a worker.
pub fn asks(line: &str, worker: impl Fn(&str) -> bool) -> bool {
    line.strip_prefix("[from ")
        .and_then(|rest| rest.split_once("] "))
        .is_some_and(|(from, text)| worker(from) && is_question(text))
}

/// Where a worker's new question goes in a lead's inbox: behind the
/// user's messages and earlier questions at the front, ahead of all other
/// mail. `first` tells whether a waiting line is one of those.
pub fn question_slot<'a>(
    inbox: impl IntoIterator<Item = &'a String>,
    first: impl Fn(&str) -> bool,
) -> usize {
    inbox.into_iter().take_while(|line| first(line)).count()
}

/// What the app does with a message to a lead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Shown in the lead's chat and read with its next turn; starts none.
    Quiet,
    /// Waits in the inbox and starts a turn when the lead is free.
    Wake,
    /// Cuts the lead's running step: it reads this as its next turn. When the
    /// step cannot be cut it waits like `Wake`.
    Cut,
}

/// A message a worker sends.
#[derive(Clone, Copy, Debug)]
pub enum Mail<'a> {
    /// The `done` action: the task is finished and its pull request is open.
    Done { summary: &'a str },
    /// A `tell`. `answers` when it answers mail from the lead; `tracked`
    /// when the app already follows the sender's pull request, so news about
    /// it is the app's to act on.
    Tell {
        text: &'a str,
        answers: bool,
        tracked: Option<u64>,
    },
}

/// Where `mail` from an agent with role `from` to one with role `to` goes.
/// `own_lead`: `to` is the lead the sender reports to.
pub fn route(from: &Role, to: &Role, own_lead: bool, mail: Mail) -> Route {
    if !matches!(from, Role::Worker { .. }) || !matches!(to, Role::Lead { .. }) {
        return Route::Wake;
    }
    match mail {
        // A finished task with its pull request is the app's to take on: it
        // reviews it, merges it in Autopilot and tells the lead when it is
        // merged, fails, or turns out to have no pull request.
        Mail::Done { summary } if is_question(summary) => Route::Cut,
        Mail::Done { summary } if own_lead && !contradicts_success(summary) => Route::Quiet,
        Mail::Done { .. } => Route::Wake,
        Mail::Tell { text, .. } if is_question(text) => Route::Cut,
        Mail::Tell {
            text,
            answers: false,
            tracked: Some(number),
        } if own_lead && is_routine(text, number) => Route::Quiet,
        Mail::Tell { .. } => Route::Wake,
    }
}

/// Skip whole code spans (including spaces and fenced examples), but keep
/// punctuation outside them, as in "Use `main`?". An unmatched backtick
/// must not hide the rest of a report.
pub fn is_question(mut text: &str) -> bool {
    while let Some((before, after)) = text.split_once('`') {
        if asks_in_prose(before) {
            return true;
        }
        let code = after.trim_start_matches('`');
        let fence = &text[before.len()..text.len() - code.len()];
        let Some((_, rest)) = code.split_once(fence) else {
            return asks_in_prose(code);
        };
        text = rest;
    }
    asks_in_prose(text)
}

fn asks_in_prose(text: &str) -> bool {
    text.split_whitespace().any(|word| {
        // A query string belongs to the link. Keep questions before the
        // link, after a Markdown link, or following a bare URL.
        let Some((before, url)) = word.split_once("://") else {
            return word.contains(['?', '？', '؟']);
        };
        let end = url.find([')', ']', '>', '؟', '？']).unwrap_or(url.len());
        before.contains(['?', '？', '؟'])
            || url[..end].ends_with('?')
            || url[end..].contains(['?', '？', '؟'])
    })
}

/// Unlike free-form mail, `done` explicitly declares success and includes
/// a description of the work. Surface contradictory news even there.
fn contradicts_success(summary: &str) -> bool {
    let lower = summary.to_lowercase().replace('’', "'");
    lower
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .any(|word| {
            word.ends_with("n't")
                || matches!(
                    word,
                    "but"
                        | "except"
                        | "red"
                        | "not"
                        | "never"
                        | "cannot"
                        | "unable"
                        | "without"
                        | "لكن"
                        | "لم"
                        | "لا"
                        | "غير"
                )
                || [
                    "fail", "block", "error", "conflict", "stuck", "need", "missing", "broken",
                    "skip", "timeout", "فشل", "تعذر",
                ]
                .iter()
                .any(|prefix| word.starts_with(prefix))
        })
}

/// Only whole, known status phrases are quiet. A positive word somewhere
/// in a longer message cannot rule out a negation, request or problem.
fn is_routine(text: &str, number: u64) -> bool {
    let lower = text
        .trim()
        .trim_end_matches('!')
        .to_ascii_lowercase()
        .replace(" and ", ",");
    let mut clauses = lower
        .split([',', '.', ':', ';', '\n'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .peekable();
    clauses.peek().is_some() && clauses.all(|phrase| routine_clause(phrase, number))
}

fn routine_clause(clause: &str, number: u64) -> bool {
    let clause = clause.strip_prefix("the ").unwrap_or(clause);
    if let Some(pr) = clause.strip_prefix("pr ") {
        let status = match pr.split_once(' ') {
            Some((id, status))
                if id.strip_prefix('#').and_then(|n| n.parse::<u64>().ok()) == Some(number) =>
            {
                status
            }
            _ => pr,
        };
        return matches!(
            status.strip_prefix("is ").unwrap_or(status),
            "open" | "opened" | "merged"
        );
    }
    let clause = clause.strip_prefix("all ").unwrap_or(clause);
    for subject in ["checks ", "tests ", "ci ", "build "] {
        if let Some(status) = clause.strip_prefix(subject) {
            let status = status
                .strip_prefix("are ")
                .or_else(|| status.strip_prefix("is "))
                .unwrap_or(status);
            return matches!(status, "green" | "passed" | "passing");
        }
    }
    matches!(
        clause,
        "done" | "finished" | "complete" | "completed" | "pushed" | "merged" | "ready for review"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKER: Role = Role::Worker { repo: 0, card: 7 };
    const LEAD: Role = Role::Lead { repo: 0 };
    const OTHER_LEAD: Role = Role::Lead { repo: 1 };

    fn tell(text: &str) -> Mail<'_> {
        Mail::Tell {
            text,
            answers: false,
            tracked: Some(12),
        }
    }

    #[test]
    fn a_finished_task_starts_no_turn_for_its_lead() {
        let done = |summary| route(&WORKER, &LEAD, true, Mail::Done { summary });
        assert_eq!(done("Added the page; PR #4."), Route::Quiet);
        assert_eq!(done("Done but tests fail"), Route::Wake);
        assert_eq!(done("PR open, checks red"), Route::Wake);
        assert_eq!(done("Checks aren't green"), Route::Wake);
        assert_eq!(done("هل أدمج؟"), Route::Cut);
    }

    #[test]
    fn a_question_cuts_the_busy_lead_also_of_another_repo() {
        let ask = tell("Does /api/users return the email field?");
        assert_eq!(route(&WORKER, &LEAD, true, ask), Route::Cut);
        assert_eq!(route(&WORKER, &OTHER_LEAD, false, ask), Route::Cut);
        // A question in an answer is still a question.
        let both = Mail::Tell {
            text: "Pushed it. Should I also rename the field?",
            answers: true,
            tracked: None,
        };
        assert_eq!(route(&WORKER, &LEAD, true, both), Route::Cut);
    }

    #[test]
    fn routine_news_to_its_own_lead_is_quiet() {
        let news = tell("PR #12 is open and the checks are green.");
        assert_eq!(route(&WORKER, &LEAD, true, news), Route::Quiet);
        // Another repo's lead does not wait for this worker's news.
        assert_eq!(route(&WORKER, &OTHER_LEAD, false, news), Route::Wake);
        // Without a pull request the app follows, the lead must hear it:
        // nothing else would tell it the task is over.
        let untracked = Mail::Tell {
            text: "Finished.",
            answers: false,
            tracked: None,
        };
        assert_eq!(route(&WORKER, &LEAD, true, untracked), Route::Wake);
    }

    #[test]
    fn an_answer_to_the_lead_wakes_it() {
        let answer = Mail::Tell {
            text: "Done, pushed.",
            answers: true,
            tracked: Some(12),
        };
        assert_eq!(route(&WORKER, &LEAD, true, answer), Route::Wake);
    }

    #[test]
    fn trouble_and_unclear_news_wake_the_lead() {
        for text in [
            "PR #12 is open but the checks failed.",
            "Blocked: the build is red.",
            "Done, but tests were not run.",
            "I need the API key.",
            "Working on it.",
            "Done but tests fail",
            "PR open, checks red",
            "Checks aren’t green",
            "PR isn't open",
            "Never merged",
            "Done. CI timed out.",
            "Done. فشل الاختبار",
            "Done. Please review.",
            "Open the file",
            "PR open, checks green ❌",
            "PR #13 is open",
            "!done",
        ] {
            assert_eq!(
                route(&WORKER, &LEAD, true, tell(text)),
                Route::Wake,
                "{text}"
            );
        }
    }

    #[test]
    fn only_worker_to_lead_mail_is_routed() {
        let chief = Role::Chief;
        let ask = tell("Which branch?");
        assert_eq!(route(&LEAD, &chief, true, ask), Route::Wake);
        assert_eq!(route(&LEAD, &WORKER, false, ask), Route::Wake);
        assert_eq!(route(&WORKER, &WORKER, false, ask), Route::Wake);
        let done = Mail::Done { summary: "Done" };
        assert_eq!(route(&chief, &LEAD, false, done), Route::Wake);
    }

    #[test]
    fn a_question_mark_in_a_link_or_code_is_no_question() {
        assert!(!is_question("Opened https://x.dev/pr?id=3 for review."));
        assert!(!is_question("Fixed `a?.b` in main.rs."));
        assert!(is_question("Which one?"));
        assert!(!is_question("Fixed `let a = read()?;` today."));
        assert!(!is_question("Example:\n```rs\nlet x = read()?;\n```"));
        assert!(is_question("Use `main`?"));
        assert!(is_question("أي فرع؟"));
        assert!(is_question("هل أستخدم `main`؟"));
        assert!(is_question("この[リンク](https://x.dev/pr?id=3)？"));
        assert!(is_question("Use https://x.dev/main?"));
        let report = "PR open, checks green. ".repeat(500);
        assert!(is_question(&format!("{report}هل أدمج؟ {report}")));
        assert!(is_question("Unclosed `example. Which branch?"));
    }

    #[test]
    fn a_long_lead_step_is_cut_only_when_mail_waits() {
        let ran = |secs, waiting: &[bool]| pause(&LEAD, secs, waiting.iter().copied());
        // Ten minutes in, with mail waiting: cut.
        assert_eq!(ran(LONG_STEP, &[false]), Some(Pause::LongStep));
        assert_eq!(ran(LONG_STEP * 3, &[false, false]), Some(Pause::LongStep));
        // Not yet ten minutes, or nothing to read: it runs on.
        assert_eq!(ran(LONG_STEP - 1, &[false]), None);
        assert_eq!(ran(LONG_STEP * 3, &[]), None);
        // Workers and the orchestrator are never cut for this.
        assert_eq!(pause(&WORKER, LONG_STEP * 3, [false]), None);
        assert_eq!(pause(&Role::Chief, LONG_STEP * 3, [false]), None);
    }

    #[test]
    fn a_waiting_question_cuts_a_lead_step_at_any_age() {
        let ran = |secs, waiting: &[bool]| pause(&LEAD, secs, waiting.iter().copied());
        // Seconds into a new step (an earlier cut was still open when the
        // question came): it is cut now, not when the step ends.
        assert_eq!(ran(2, &[true]), Some(Pause::Question));
        assert_eq!(ran(2, &[false, true]), Some(Pause::Question));
        assert_eq!(ran(LONG_STEP, &[false, true]), Some(Pause::Question));
        // Already read by the step: nothing left, nothing cut again.
        assert_eq!(ran(2, &[]), None);
        assert_eq!(pause(&WORKER, 2, [true]), None);
    }

    #[test]
    fn only_a_workers_question_in_the_inbox_counts() {
        let worker = |name: &str| name == "web-7";
        assert!(asks("[from web-7] Which branch?", worker));
        assert!(asks("[from web-7] Task finished. Merge it now?", worker));
        assert!(!asks("[from web-7] PR open, checks green.", worker));
        assert!(!asks("[from web-7] Fixed `a?.b`.", worker));
        // The user and other agents are not workers.
        assert!(!asks("[from user] Which branch?", worker));
        assert!(!asks("[from lead:web] Which branch?", worker));
        assert!(!asks("Which branch?", worker));
    }

    #[test]
    fn a_question_goes_ahead_of_other_mail_but_behind_the_user() {
        let inbox = |lines: &[&str]| lines.iter().map(|l| l.to_string()).collect::<Vec<_>>();
        let first = |line: &str| line.starts_with("[from user]") || line.ends_with('?');
        // Ahead of routine mail and events.
        assert_eq!(question_slot(&inbox(&["[from app] PR merged."]), first), 0);
        // Behind the user's message and an earlier question, in order.
        let waiting = inbox(&[
            "[from user] Look at the logs.",
            "[from web-7] Which branch?",
            "[from app] PR merged.",
            "[from web-8] Which port?",
        ]);
        assert_eq!(question_slot(&waiting, first), 2);
        assert_eq!(question_slot(&inbox(&[]), first), 0);
    }

    #[test]
    fn routine_needs_good_news_and_no_trouble() {
        assert!(is_routine("Finished: PR #4 merged.", 4));
        assert!(is_routine("Done!", 4));
        assert!(is_routine("PR open, checks green", 4));
        assert!(is_routine("All checks passed, ready for review.", 4));
        assert!(!is_routine("Checks failing on Windows.", 4));
        assert!(!is_routine("Still working.", 4));
        assert!(!is_routine("Done? Not sure.", 4));
    }
}
