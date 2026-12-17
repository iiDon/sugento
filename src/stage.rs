//! The stage of a running task, read from the live line of its worker's
//! stream ("Running cargo test", "Running gh pr checks 12 --watch"), and the
//! column that stage belongs in. Only real events move a card: nothing here
//! is timed or made up.

use crate::model::{BoardColumn, Card, Kind, PrInfo, Project};
use crate::review::Verdict;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// Thinking, reporting, or talking to another agent.
    #[default]
    Other,
    /// Reading or changing the code.
    Code,
    /// Running the tests, a build, a linter or a format check.
    Test,
    /// Watching the checks of the pull request.
    WaitCi,
    /// Committing or pushing the branch.
    Push,
    /// Opening the pull request.
    OpenPr,
}

/// The stage of a live line as the runner writes it (`runner::describe_tool`).
pub fn of(step: &str) -> Stage {
    if let Some(command) = step.strip_prefix("Running ") {
        return of_command(command);
    }
    let code = step.starts_with("Editing ")
        || step.starts_with("Writing ")
        || (step.starts_with("Reading ") && step != "Reading messages")
        || step.starts_with("Searching ");
    if code { Stage::Code } else { Stage::Other }
}

/// Only unquoted shell separators start another command. A commit message
/// or a quoted path may contain what looks like another command.
pub fn parts(command: &str) -> impl Iterator<Item = &str> {
    let mut quote = None;
    let mut escaped = false;
    command.trim_end_matches('\u{2026}').split(move |c| {
        if escaped {
            escaped = false;
        } else if quote == Some(c) {
            quote = None;
        } else if quote != Some('\'') && matches!(c, '\\' | '`') {
            escaped = true;
        } else if quote.is_none() {
            if matches!(c, '"' | '\'') {
                quote = Some(c);
            } else {
                return matches!(c, '&' | ';' | '|');
            }
        }
        false
    })
}

/// The stage of a shell command. A chain counts by its furthest part:
/// `cargo fmt --check && git push` is a push.
fn of_command(command: &str) -> Stage {
    parts(command).map(of_part).max().unwrap_or(Stage::Code)
}

fn of_part(part: &str) -> Stage {
    let mut words = part
        .split_whitespace()
        .skip_while(|word| word.contains('='))
        .map(|word| word.trim_matches(['"', '\'']));
    let Some(first) = words.next() else {
        return Stage::Other;
    };
    let program = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let program = program.strip_suffix(".exe").unwrap_or(program);
    let sub = words.next().unwrap_or_default();
    let third = words.next().unwrap_or_default();
    const TESTERS: [&str; 12] = [
        "pytest", "jest", "vitest", "tsc", "eslint", "ruff", "mypy", "rspec", "phpunit", "mocha",
        "flake8", "prettier",
    ];
    const SCRIPTS: [&str; 6] = ["test", "lint", "build", "check", "typecheck", "format"];
    match (program, sub, third) {
        ("cd", ..) => Stage::Other,
        ("git", "push", _) | ("git", "commit", _) => Stage::Push,
        ("gh", "pr", "create") => Stage::OpenPr,
        ("gh", "pr", "view" | "status" | "list") => Stage::Other,
        ("gh", "pr", "checks") | ("gh", "run", "watch" | "view") => Stage::WaitCi,
        ("cargo", "test" | "nextest" | "clippy" | "check" | "build" | "fmt", _)
        | ("go", "test" | "vet" | "build", _)
        | ("dotnet", "test" | "build", _)
        | ("make", "test" | "check" | "lint", _) => Stage::Test,
        ("npm" | "pnpm" | "yarn" | "bun", "test" | "t", _) => Stage::Test,
        ("npm" | "pnpm" | "yarn" | "bun", "run", script) if SCRIPTS.contains(&script) => {
            Stage::Test
        }
        ("pnpm" | "yarn" | "bun", script, _) if SCRIPTS.contains(&script) => Stage::Test,
        ("npx" | "pnpx" | "bunx", tool, _) if TESTERS.contains(&tool) => Stage::Test,
        ("python" | "python3" | "py", "-m", tool) if TESTERS.contains(&tool) => Stage::Test,
        (tool, ..) if TESTERS.contains(&tool) => Stage::Test,
        _ => Stage::Code,
    }
}

/// The plain words for a command whose stage says more than its name:
/// "Pushing the branch" for `git push`. None for any other command.
pub fn line(command: &str) -> Option<&'static str> {
    // The furthest part names the line, as in `of_command`.
    let part = parts(command).max_by_key(|part| of_part(part))?;
    Some(match of_part(part) {
        Stage::Push if part.split_whitespace().any(|word| word == "commit") => "Committing",
        Stage::Push => "Pushing the branch",
        Stage::OpenPr => "Opening the pull request",
        Stage::WaitCi => "Waiting for CI",
        _ => return None,
    })
}

/// The pull request still open, if the card has one.
fn open(card: &Card) -> Option<&PrInfo> {
    card.pr.as_ref().filter(|pr| pr.state == "OPEN")
}

/// What the worker of this card has to fix, if anything: a failed check,
/// requested changes, a conflict, or the app's own review findings.
fn fixing(card: &Card) -> Option<&'static str> {
    let pr = open(card)?;
    if pr.checks_failed > 0 {
        return Some("Fixing the failed check");
    }
    if pr.review == "CHANGES_REQUESTED" {
        return Some("Fixing requested changes");
    }
    if pr.mergeable == "CONFLICTING" {
        return Some("Fixing the merge conflict");
    }
    let review = &card.review;
    (review.verdict == Verdict::Findings && review.pr == pr.number).then(|| {
        if review.spent {
            review.word()
        } else {
            "Fixing review findings"
        }
    })
}

/// The column of a card whose worker is running, by the stage of its work.
/// None keeps it in its working column.
///
/// Changing the branch (code, tests, a push) is work. With no pull request
/// yet, opening one moves the card to checking. Once one is open and nothing
/// is left to fix, the card goes where the pull request is: checking while
/// CI or a review runs, ready once it can be merged.
pub fn column(stage: Stage, card: &Card) -> Option<Kind> {
    let Some(pr) = open(card) else {
        return matches!(stage, Stage::OpenPr | Stage::WaitCi).then_some(Kind::InReview);
    };
    if matches!(stage, Stage::Code | Stage::Test | Stage::Push) || fixing(card).is_some() {
        return None;
    }
    if pr.checks_total == 0 || (card.review.pr == pr.number && card.review.running) {
        return Some(Kind::InReview);
    }
    Some(pr.placement().0)
}

/// The few words a card's foot shows for the stage of a running worker:
/// "Testing", "CI 3/5 passed", "Fixing the failed check". None when the
/// stage says nothing more than the live line.
pub fn word(stage: Stage, card: &Card) -> Option<String> {
    if let Some(fix) = fixing(card) {
        return Some(fix.to_owned());
    }
    let ci = || {
        open(card)
            .filter(|pr| pr.checks_total > 0)
            .map(|pr| format!("CI {}/{} passed", pr.checks_passed, pr.checks_total))
    };
    match stage {
        Stage::Code => Some("Writing code".to_owned()),
        Stage::Test => Some("Testing".to_owned()),
        Stage::Push => Some("Pushing".to_owned()),
        Stage::OpenPr if open(card).is_none() => Some("Opening the pull request".to_owned()),
        Stage::WaitCi | Stage::OpenPr | Stage::Other => match open(card) {
            Some(pr) if pr.review == "REVIEW_REQUIRED" && pr.checks_passed == pr.checks_total => {
                Some("Awaiting review".to_owned())
            }
            Some(pr) if pr.checks_total == 0 => Some("Waiting for CI".to_owned()),
            Some(pr) if stage == Stage::Other => Some(pr.placement().1),
            None if stage == Stage::Other => None,
            _ => Some(ci().unwrap_or_else(|| "Waiting for CI".to_owned())),
        },
    }
}

/// "2/3" when the card's pull request has checks; for "Waiting for CI".
pub fn checks(card: &Card) -> Option<String> {
    open(card)
        .filter(|pr| pr.checks_total > 0)
        .map(|pr| format!("{}/{}", pr.checks_passed, pr.checks_total))
}

/// The column a card is drawn in (`Project::column_for`, which follows its
/// stage). `counts` counts the card there, and the card popup's badge names
/// it and colours both itself and the status box below with its kind, so the
/// board, the summary and the popup cannot disagree.
pub fn shown<'a>(project: &'a Project, card: &Card) -> Option<&'a BoardColumn> {
    project.column_for(card)
}

/// The kind of the column a card is drawn in; its own kind if no column is.
pub fn shown_kind(project: &Project, card: &Card) -> Kind {
    shown(project, card).map_or(card.kind, |column| column.kind)
}

/// The number of cards of these repos in each column, in board order. A card
/// counts in the column it is drawn in (`shown`); archived cards are not
/// drawn, so they do not count.
///
/// Every number on the board that counts cards comes from here: the summary
/// row, the column headers, the collapsed strips and the red sidebar badge.
pub fn counts(project: &Project, repos: &[usize]) -> Vec<(u64, usize)> {
    let mut counts: Vec<(u64, usize)> = project.columns.iter().map(|c| (c.id, 0)).collect();
    for card in &project.cards {
        if !repos.contains(&card.repo) || card.is_archived() {
            continue;
        }
        let Some(column) = shown(project, card) else {
            continue;
        };
        if let Some((_, many)) = counts.iter_mut().find(|(id, _)| *id == column.id) {
            *many += 1;
        }
    }
    counts
}

/// The cards of these repos in one column.
pub fn in_column(project: &Project, repos: &[usize], column: u64) -> usize {
    counts(project, repos)
        .into_iter()
        .find_map(|(id, many)| (id == column).then_some(many))
        .unwrap_or(0)
}

/// The cards of these repos that wait for the user: those in the "Your call"
/// columns. The same number as those columns show.
pub fn your_call(project: &Project, repos: &[usize]) -> usize {
    counts(project, repos)
        .into_iter()
        .filter(|(id, _)| {
            project
                .column(*id)
                .is_some_and(|c| c.kind == Kind::NeedsYou)
        })
        .map(|(_, many)| many)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_line_names_its_stage() {
        let cases = [
            ("Editing ui.rs", Stage::Code),
            ("Reading main.rs", Stage::Code),
            ("Searching the code", Stage::Code),
            ("Reading messages", Stage::Other),
            ("Thinking", Stage::Other),
            ("Telling lead:web", Stage::Other),
            ("Running ls -la", Stage::Code),
            ("Running cargo test --workspace", Stage::Test),
            ("Running cd C:/x && cargo test", Stage::Test),
            ("Running RUST_LOG=1 cargo clippy", Stage::Test),
            ("Running npm run lint", Stage::Test),
            ("Running npm test -- --run", Stage::Test),
            ("Running python -m pytest -q", Stage::Test),
            ("Running npx vitest run", Stage::Test),
            ("Running cargo fmt --check && git push", Stage::Push),
            ("Running git commit -am \"Fix\"", Stage::Push),
            ("Running git commit -m 'fix; gh pr create now'", Stage::Push),
            ("Running git push -u origin fix-x", Stage::Push),
            ("Running gh pr create --fill", Stage::OpenPr),
            ("Running git push && gh pr create --fill", Stage::OpenPr),
            ("Running gh pr checks 12 --watch", Stage::WaitCi),
            ("Running gh run watch 99", Stage::WaitCi),
        ];
        for (step, stage) in cases {
            assert_eq!(of(step), stage, "{step}");
        }
        assert_eq!(line("git push -u origin x"), Some("Pushing the branch"));
        assert_eq!(line("git commit -m x"), Some("Committing"));
        assert_eq!(
            line("cargo fmt && gh pr create --fill"),
            Some("Opening the pull request")
        );
        assert_eq!(line("gh pr checks 3 --watch"), Some("Waiting for CI"));
        assert_eq!(line("cargo test"), None);
    }

    fn card(pr: Option<PrInfo>) -> Card {
        let mut card = crate::demo::state().projects.remove(0).cards.remove(0);
        card.pr = pr;
        card.review = Default::default();
        card
    }

    fn pr(passed: u32, total: u32, failed: u32, review: &str) -> Option<PrInfo> {
        Some(PrInfo {
            number: 7,
            state: "OPEN".to_owned(),
            review: review.to_owned(),
            mergeable: "MERGEABLE".to_owned(),
            checks_total: total,
            checks_passed: passed,
            checks_failed: failed,
            ..PrInfo::default()
        })
    }

    #[test]
    fn real_stages_pick_the_column() {
        let none = card(None);
        assert_eq!(column(Stage::Code, &none), None);
        assert_eq!(column(Stage::Test, &none), None);
        assert_eq!(column(Stage::Push, &none), None);
        assert_eq!(column(Stage::OpenPr, &none), Some(Kind::InReview));
        assert_eq!(column(Stage::WaitCi, &none), Some(Kind::InReview));
        // CI running: the card waits in checking, and comes back for work.
        let running = card(pr(1, 3, 0, ""));
        assert_eq!(column(Stage::WaitCi, &running), Some(Kind::InReview));
        assert_eq!(column(Stage::Other, &running), Some(Kind::InReview));
        assert_eq!(column(Stage::Code, &running), None);
        assert_eq!(word(Stage::WaitCi, &running).unwrap(), "CI 1/3 passed");
        assert_eq!(checks(&running).unwrap(), "1/3");
        // CI not started yet is not ready.
        let fresh = card(pr(0, 0, 0, ""));
        assert_eq!(column(Stage::WaitCi, &fresh), Some(Kind::InReview));
        assert_eq!(column(Stage::Other, &fresh), Some(Kind::InReview));
        assert_eq!(word(Stage::WaitCi, &fresh).unwrap(), "Waiting for CI");
        assert_eq!(word(Stage::Other, &fresh).unwrap(), "Waiting for CI");
        // Review asked.
        let review = card(pr(3, 3, 0, "REVIEW_REQUIRED"));
        assert_eq!(column(Stage::Other, &review), Some(Kind::InReview));
        // All green.
        let green = card(pr(3, 3, 0, "APPROVED"));
        assert_eq!(column(Stage::WaitCi, &green), Some(Kind::Ready));
        // CI failed or the review found problems: the worker is fixing it.
        let failed = card(pr(2, 3, 1, ""));
        assert_eq!(column(Stage::WaitCi, &failed), None);
        assert_eq!(
            word(Stage::Test, &failed).unwrap(),
            "Fixing the failed check"
        );
        let changes = card(pr(3, 3, 0, "CHANGES_REQUESTED"));
        assert_eq!(column(Stage::Other, &changes), None);
        let mut conflict = card(pr(3, 3, 0, "APPROVED"));
        conflict.pr.as_mut().unwrap().mergeable = "CONFLICTING".into();
        assert_eq!(column(Stage::WaitCi, &conflict), None);
        assert_eq!(
            word(Stage::Other, &conflict).unwrap(),
            "Fixing the merge conflict"
        );
        let mut findings = card(pr(3, 3, 0, ""));
        findings.review.pr = 7;
        findings.review.verdict = Verdict::Findings;
        assert_eq!(column(Stage::Other, &findings), None);
        assert_eq!(
            word(Stage::Other, &findings).unwrap(),
            "Fixing review findings"
        );
        findings.review.spent = true;
        assert_eq!(column(Stage::WaitCi, &findings), None);
        findings.review.pr = 8;
        assert_eq!(column(Stage::WaitCi, &findings), Some(Kind::Ready));
        // A closed pull request is not followed.
        let mut closed = card(pr(3, 3, 0, ""));
        closed.pr.as_mut().unwrap().state = "CLOSED".to_owned();
        assert_eq!(column(Stage::Other, &closed), None);
    }
}
