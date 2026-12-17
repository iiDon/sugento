//! How long each task took and what it cost.
//!
//! A task's time from start to merged is split by what it was waiting on, so
//! the parts always add up to the whole. Tokens are only what the tools
//! report themselves: a turn without a count is shown as unknown, never
//! guessed.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{Card, Project};

/// The longest wait that counts for one turn's first output.
const LONGEST_WAIT: Duration = Duration::from_secs(600);

/// What a task is waiting on right now.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// Nothing is moving it on but a message: it starts, waits for a free
    /// place, a usage limit, its lead or the user.
    #[default]
    Message,
    /// A turn of its worker is running.
    Working,
    /// The pull request waits for a review or a merge.
    Review,
    /// The pull request's checks are running.
    Checks,
    /// Merged or closed: the clock stands still.
    Stopped,
}

/// Tokens as a tool counts them. `input` leaves out what came from the cache.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

impl Tokens {
    pub fn total(self) -> u64 {
        self.input + self.cached + self.output
    }

    fn plus(self, other: Tokens) -> Tokens {
        Tokens {
            input: self.input + other.input,
            cached: self.cached + other.cached,
            output: self.output + other.output,
        }
    }

    fn minus(self, other: Tokens) -> Option<Tokens> {
        Some(Tokens {
            input: self.input.checked_sub(other.input)?,
            cached: self.cached.checked_sub(other.cached)?,
            output: self.output.checked_sub(other.output)?,
        })
    }
}

/// The numbers of one task, saved with its card.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Metrics {
    /// When the time below was last added up, in Unix seconds. 0 for a task
    /// from an older version, which is not measured.
    pub since: u64,
    pub phase: Phase,
    /// Seconds spent in each phase.
    pub working: u64,
    pub message: u64,
    pub review: u64,
    pub checks: u64,
    pub turns: u32,
    /// Milliseconds from sending a prompt to the first output, added up.
    pub first_output_ms: u64,
    /// Turns in that sum: one that gave no output is left out.
    pub answered: u32,
    /// Empty resumed turns (`num_turns: 0`) whose prompt was sent again.
    pub resent: u32,
    /// A turn is counted and has not ended yet.
    pub open: bool,
    /// That turn gave its token count.
    pub heard: bool,
    /// Turns that ended without a token count.
    pub silent: u32,
    /// None until a tool reports a count.
    pub tokens: Option<Tokens>,
    /// The last running total, for tools that report one for the whole chat.
    pub chat_total: Tokens,
}

impl Metrics {
    /// The numbers of a task that starts now.
    pub fn start(now: u64) -> Self {
        Self {
            since: now,
            ..Self::default()
        }
    }

    pub fn measured(&self) -> bool {
        self.since > 0
    }

    /// From start to merged (or to now), in seconds.
    pub fn total_time(&self) -> u64 {
        self.working + self.message + self.review + self.checks
    }

    /// Adds the time since the last look to the phase it was spent in.
    fn advance(&mut self, now: u64, next: Phase) {
        let passed = now.saturating_sub(self.since);
        match self.phase {
            Phase::Working => self.working += passed,
            Phase::Message => self.message += passed,
            Phase::Review => self.review += passed,
            Phase::Checks => self.checks += passed,
            Phase::Stopped => {}
        }
        self.since = now;
        self.phase = next;
    }

    /// The numbers as they stand at `now`.
    pub fn at(mut self, now: u64) -> Self {
        self.advance(now, self.phase);
        self
    }

    /// Notes whether a turn is running, to count turns.
    fn turn(&mut self, running: bool) {
        if running && !self.open {
            self.turns += 1;
            self.open = true;
            self.heard = false;
        } else if !running && self.open {
            self.open = false;
            if !self.heard {
                self.silent += 1;
            }
        }
    }

    /// Notes how long a turn took to give its first output.
    pub fn answered(&mut self, after: Duration) {
        // A sleeping laptop or a long wait must not skew the average.
        let ms = u64::try_from(after.min(LONGEST_WAIT).as_millis()).unwrap_or(0);
        self.first_output_ms = self.first_output_ms.saturating_add(ms);
        self.answered = self.answered.saturating_add(1);
    }

    /// Notes an empty resumed turn that was sent again.
    pub fn resent(&mut self) {
        self.resent = self.resent.saturating_add(1);
    }

    /// Adds a count the tool reported. `running_total` says the count covers
    /// the whole chat so far, so only what is new is added.
    pub fn used(&mut self, count: Tokens, running_total: bool) {
        let new = if running_total {
            // A smaller total means a new chat.
            let new = count.minus(self.chat_total).unwrap_or(count);
            self.chat_total = count;
            new
        } else {
            count
        };
        self.tokens = Some(self.tokens.unwrap_or_default().plus(new));
        self.heard = true;
    }

    /// The token total in words: "unknown" with no count at all, and "+" when
    /// some turns gave none, so the real number is higher.
    pub fn token_text(&self) -> String {
        match self.tokens {
            None => "unknown".to_owned(),
            Some(tokens) if self.silent > 0 => format!("{}+", short(tokens.total())),
            Some(tokens) => short(tokens.total()),
        }
    }

    /// The one small line on a card.
    pub fn line(&self, now: u64) -> String {
        let turns = if self.turns == 1 { "turn" } else { "turns" };
        format!(
            "{} · {} {turns} · {} tokens",
            span(self.at(now).total_time()),
            self.turns,
            self.token_text()
        )
    }
}

/// Looks at every measured task and moves its clock on. Called whenever
/// something about the board changed.
pub fn observe(project: &mut Project, now: u64) {
    for index in 0..project.cards.len() {
        let card = &project.cards[index];
        if !card.metrics.measured() {
            continue;
        }
        let worker = project.agent(card.worker);
        let running = worker.is_some_and(|a| a.busy);
        let mail = worker.is_some_and(|a| !a.inbox.is_empty());
        let phase = phase(card, running, mail);
        let metrics = &mut project.cards[index].metrics;
        metrics.turn(running);
        metrics.advance(now, phase);
    }
}

fn phase(card: &Card, running: bool, mail: bool) -> Phase {
    if card.merged {
        Phase::Stopped
    } else if running {
        Phase::Working
    } else if mail {
        // Whatever the pull request does, the next step is reading the message.
        Phase::Message
    } else {
        match &card.pr {
            Some(pr) if pr.state == "OPEN" => {
                if pr.checks_passed + pr.checks_failed < pr.checks_total {
                    Phase::Checks
                } else {
                    Phase::Review
                }
            }
            _ => Phase::Message,
        }
    }
}

/// After a restart nothing runs: the time the app was closed was not spent
/// working, and a turn it cut off will never report its count.
pub fn loaded(projects: &mut [Project]) {
    for card in projects.iter_mut().flat_map(|p| p.cards.iter_mut()) {
        let metrics = &mut card.metrics;
        if metrics.phase == Phase::Working {
            metrics.phase = Phase::Message;
        }
        metrics.turn(false);
    }
}

/// The sum of many tasks, for the last row of the table.
pub fn sum<'a>(all: impl IntoIterator<Item = &'a Metrics>) -> Metrics {
    all.into_iter().fold(Metrics::default(), |mut sum, one| {
        sum.working += one.working;
        sum.message += one.message;
        sum.review += one.review;
        sum.checks += one.checks;
        sum.turns += one.turns;
        sum.first_output_ms = sum.first_output_ms.saturating_add(one.first_output_ms);
        sum.answered = sum.answered.saturating_add(one.answered);
        sum.resent = sum.resent.saturating_add(one.resent);
        sum.silent += one.silent;
        sum.tokens = match (sum.tokens, one.tokens) {
            (Some(a), Some(b)) => Some(a.plus(b)),
            (a, b) => a.or(b),
        };
        // A task with turns but no count at all makes the sum too small.
        if one.tokens.is_none() && one.silent == 0 && one.turns > 0 {
            sum.silent += 1;
        }
        sum
    })
}

/// The token count in Claude Code's `result` line.
pub fn claude_usage(line: &Value) -> Option<Tokens> {
    if line["type"].as_str() != Some("result") {
        return None;
    }
    // Newer versions list every model used since the last result, helpers
    // included. `modelUsage` is not used: it covers the whole resumed chat.
    if let Some(models) = line["model_usage_since_last_result"].as_object()
        && !models.is_empty()
    {
        return models.values().try_fold(Tokens::default(), |sum, model| {
            Some(sum.plus(Tokens {
                input: model["inputTokens"].as_u64()?
                    + model["cacheCreationInputTokens"].as_u64().unwrap_or(0),
                cached: model["cacheReadInputTokens"].as_u64().unwrap_or(0),
                output: model["outputTokens"].as_u64()?,
            }))
        });
    }
    let usage = &line["usage"];
    Some(Tokens {
        input: usage["input_tokens"].as_u64()?
            + usage["cache_creation_input_tokens"].as_u64().unwrap_or(0),
        cached: usage["cache_read_input_tokens"].as_u64().unwrap_or(0),
        output: usage["output_tokens"].as_u64()?,
    })
}

/// The token count in Codex's `turn.completed` line: a total for the whole
/// chat. Its input count includes the cached part.
pub fn codex_usage(line: &Value) -> Option<Tokens> {
    if line["type"].as_str() != Some("turn.completed") {
        return None;
    }
    split_cached(&line["usage"], "cached_input_tokens")
}

/// The token count of a live Codex process (`codex app-server`): the chat's
/// running total in a `thread/tokenUsage/updated` line, as `codex exec` gives
/// it in `turn.completed`.
pub fn codex_live_usage(total: &Value) -> Option<Tokens> {
    let usage = serde_json::json!({
        "input_tokens": total["inputTokens"],
        "cached_input_tokens": total["cachedInputTokens"],
        "output_tokens": total["outputTokens"],
    });
    split_cached(&usage, "cached_input_tokens")
}

/// The token count in Gemini's `result` line, as its documentation has it.
pub fn gemini_usage(line: &Value) -> Option<Tokens> {
    if line["type"].as_str() != Some("result") {
        return None;
    }
    split_cached(&line["stats"], "cached")
}

fn split_cached(usage: &Value, cached: &str) -> Option<Tokens> {
    let input = usage["input_tokens"].as_u64()?;
    let output = usage["output_tokens"].as_u64()?;
    let cached = usage[cached].as_u64().unwrap_or(0).min(input);
    // All zero means the tool had nothing to tell.
    (input + output > 0).then_some(Tokens {
        input: input - cached,
        cached,
        output,
    })
}

/// A length of time: "45s", "12m", "3h 05m".
pub fn span(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// A token count: "950", "12.3k", "1.2M".
pub fn short(count: u64) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..999_950 => format!("{:.1}k", count as f64 / 1_000.0),
        _ => format!("{:.1}M", count as f64 / 1_000_000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, PrInfo};
    use serde_json::json;

    fn tokens(input: u64, cached: u64, output: u64) -> Tokens {
        Tokens {
            input,
            cached,
            output,
        }
    }

    fn pr(passed: u32, total: u32) -> PrInfo {
        PrInfo {
            number: 1,
            branch: "b".to_owned(),
            state: "OPEN".to_owned(),
            review: String::new(),
            mergeable: "MERGEABLE".to_owned(),
            checks_total: total,
            checks_passed: passed,
            checks_failed: 0,
        }
    }

    /// The demo project with one measured card, started at 1000.
    fn project() -> Project {
        let mut project = crate::demo::state().projects.remove(0);
        project.cards.truncate(1);
        let card = &mut project.cards[0];
        card.metrics = Metrics::start(1000);
        card.merged = false;
        card.pr = None;
        let worker = card.worker;
        let agent = project.agent_mut(worker).unwrap();
        agent.busy = false;
        agent.inbox.clear();
        project
    }

    #[test]
    fn the_time_is_split_and_adds_up_to_the_whole() {
        let mut project = project();
        let worker = project.cards[0].worker;
        let busy = |project: &mut Project, on| project.agent_mut(worker).unwrap().busy = on;

        // 10 s before it starts, then 100 s of work.
        busy(&mut project, true);
        observe(&mut project, 1010);
        busy(&mut project, false);
        project.cards[0].pr = Some(pr(0, 2));
        observe(&mut project, 1110);
        // 50 s of checks, 30 s of review.
        project.cards[0].pr = Some(pr(2, 2));
        observe(&mut project, 1160);
        // A message arrives: 5 s until it is read, 20 s more work.
        let agent = project.agent_mut(worker).unwrap();
        agent.inbox.push_back("fix it".to_owned());
        observe(&mut project, 1190);
        project.agent_mut(worker).unwrap().inbox.clear();
        busy(&mut project, true);
        observe(&mut project, 1195);
        busy(&mut project, false);
        observe(&mut project, 1215);
        project.cards[0].merged = true;
        observe(&mut project, 1220);
        // Nothing counts after the merge.
        observe(&mut project, 9000);

        let m = project.cards[0].metrics;
        assert_eq!(
            (m.working, m.message, m.checks, m.review),
            (120, 15, 50, 35)
        );
        assert_eq!(m.total_time(), 220);
        assert_eq!(m.at(9999).total_time(), 220);
        assert_eq!((m.turns, m.silent), (2, 2));
    }

    #[test]
    fn a_restart_counts_the_closed_time_as_waiting() {
        let mut project = project();
        project.cards[0].metrics = Metrics {
            since: 100,
            phase: Phase::Working,
            working: 7,
            turns: 1,
            open: true,
            ..Metrics::default()
        };
        loaded(std::slice::from_mut(&mut project));
        observe(&mut project, 160);
        let m = project.cards[0].metrics;
        assert_eq!((m.working, m.message, m.open, m.silent), (7, 60, false, 1));
    }

    #[test]
    fn counts_add_up_and_a_running_total_adds_only_what_is_new() {
        let mut m = Metrics::start(1);
        assert_eq!(m.token_text(), "unknown");
        m.turn(true);
        m.used(tokens(10, 20, 5), false);
        m.used(tokens(1, 2, 3), false);
        m.turn(false);
        assert_eq!(m.tokens, Some(tokens(11, 22, 8)));
        assert_eq!(m.token_text(), "41");

        let mut m = Metrics::start(1);
        m.used(tokens(100, 0, 10), true);
        m.used(tokens(150, 40, 30), true);
        assert_eq!(m.tokens, Some(tokens(150, 40, 30)));
        // A new chat starts its total again.
        m.used(tokens(7, 0, 1), true);
        assert_eq!(m.tokens, Some(tokens(157, 40, 31)));

        // A turn without a count: the number is only a lower bound.
        m.turn(true);
        m.turn(false);
        assert_eq!(m.token_text(), "228+");

        let blind = Metrics {
            turns: 1,
            working: 3,
            silent: 1,
            ..Metrics::default()
        };
        let all = sum([&m, &blind]);
        assert_eq!((all.working, all.turns), (3, 2));
        assert_eq!(all.token_text(), "228+");
    }

    #[test]
    fn the_wait_for_first_output_adds_up() {
        let mut m = Metrics::start(1);
        m.answered(Duration::from_millis(5300));
        m.answered(Duration::from_millis(1200));
        let all = sum([&m, &m]);
        assert_eq!((all.first_output_ms, all.answered), (13_000, 4));
        // One sample is capped; the sums do not overflow.
        let mut m = Metrics::start(1);
        m.answered(Duration::from_secs(36_000));
        assert_eq!(m.first_output_ms, 600_000);
        m.first_output_ms = u64::MAX;
        m.answered = u32::MAX;
        m.answered(Duration::from_secs(1));
        assert_eq!((m.first_output_ms, m.answered), (u64::MAX, u32::MAX));
        assert_eq!(sum([&m, &m]).first_output_ms, u64::MAX);
    }

    #[test]
    fn counts_are_read_from_each_tools_output() {
        let claude = json!({"type": "result", "usage": {
            "input_tokens": 2, "cache_creation_input_tokens": 100,
            "cache_read_input_tokens": 200, "output_tokens": 4}});
        assert_eq!(claude_usage(&claude), Some(tokens(102, 200, 4)));
        let models = json!({"type": "result", "model_usage_since_last_result": {
            "a": {"inputTokens": 1, "cacheCreationInputTokens": 2,
                  "cacheReadInputTokens": 3, "outputTokens": 4},
            "b": {"inputTokens": 10, "outputTokens": 40}}});
        assert_eq!(claude_usage(&models), Some(tokens(13, 3, 44)));
        let codex = json!({"type": "turn.completed", "usage": {
            "input_tokens": 100, "cached_input_tokens": 60, "output_tokens": 9}});
        assert_eq!(codex_usage(&codex), Some(tokens(40, 60, 9)));
        let gemini = json!({"type": "result", "stats": {
            "input_tokens": 8, "output_tokens": 2}});
        assert_eq!(gemini_usage(&gemini), Some(tokens(8, 0, 2)));

        for none in [
            json!({"type": "result"}),
            json!({"type": "assistant", "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ] {
            assert_eq!(claude_usage(&none), None);
            assert_eq!(gemini_usage(&none), None);
        }
    }

    #[test]
    fn numbers_are_written_short() {
        assert_eq!(span(45), "45s");
        assert_eq!(span(720), "12m");
        assert_eq!(span(3900), "1h 05m");
        assert_eq!(short(950), "950");
        assert_eq!(short(12_345), "12.3k");
        assert_eq!(short(999_999), "1.0M");
        let mut m = Metrics::start(100);
        m.turns = 1;
        m.phase = Phase::Working;
        assert_eq!(m.line(160), "1m · 1 turn · unknown tokens");
    }

    #[test]
    fn a_card_saved_by_v0_11_1_loads_unmeasured() {
        let old = r#"{"id":1,"repo":0,"title":"t","branch":"b","worktree":"w","worker":2,
            "pr":null,"column":"Working","label":"","updated":5,"needs_user":false,
            "needs_label":"","done":false,"last_alert":"","fix_attempts":0}"#;
        let card: Card = serde_json::from_str(old).unwrap();
        assert_eq!(card.metrics, Metrics::default());
        assert!(!card.metrics.measured());
        assert_eq!(card.kind, Kind::Working);

        // And it stays unmeasured.
        let mut project = project();
        project.cards[0] = card;
        observe(&mut project, 1000);
        assert_eq!(project.cards[0].metrics, Metrics::default());
    }
}
