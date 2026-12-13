//! The app reviews pull requests itself, several at a time, so the lead is not
//! in the way. A green pull request without a review gets a fresh reviewer
//! turn. Its findings go back to the author as a fix task. In Autopilot a
//! clean one is merged, once its branch is up to date and green.
//!
//! The decisions are plain functions at the top. The calls to GitHub and the
//! reviewer turns are below them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use iced::Task;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{Agent, AgentId, Card, Mode, ModelSpec, PrInfo, Role, Who, now};
use crate::runner::{self, RunEvent, Tree, TurnRequest};
use crate::{App, Message, github, prompts, queue, resume, words};

/// Seconds between two looks at the same pull request.
const LOOK_EVERY: u64 = 30;
/// How much of a review is sent to the author.
const FINDINGS_MOST: usize = 3000;
/// How long GitHub gets to move the branch after an update was asked for.
const UPDATE_WAIT: u64 = 120;
const CLEAN: &str = "VERDICT: CLEAN";
const FINDINGS: &str = "VERDICT: FINDINGS";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Verdict {
    #[default]
    None,
    Clean,
    Findings,
    /// The reviewer's turn failed or gave no verdict.
    Failed,
}

/// The review of a card's pull request, saved with the card.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Review {
    pub pr: u64,
    /// The commit that was reviewed.
    pub head: String,
    pub verdict: Verdict,
    /// The reviewer's own id. It is never an agent of the team.
    pub by: u64,
    /// The most checks seen on this pull request.
    pub checks: u32,
    /// The app asked GitHub to merge the base branch into this one.
    pub updating: bool,
    /// GitHub refused the merge; it is left to the user.
    pub refused: bool,
    /// Findings came back and no fix try was left.
    pub spent: bool,
    /// Unix seconds before which nothing new is started: after a usage limit
    /// or while an update is on its way.
    pub wait_until: u64,
    #[serde(skip)]
    pub running: bool,
}

impl Review {
    /// The status word on the card.
    pub fn word(&self) -> &'static str {
        match self.verdict {
            _ if self.running => "Reviewing",
            Verdict::None => "",
            Verdict::Clean => "Review: clean",
            // The important words come first: a narrow card cuts the end.
            Verdict::Findings if self.spent => "Check it: not fixed",
            Verdict::Findings => "Review: findings",
            Verdict::Failed => "Check it: review failed",
        }
    }
}

/// What GitHub says about one pull request right now.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub number: u64,
    pub head: String,
    pub open: bool,
    /// GitHub is sure it can be merged.
    pub mergeable: bool,
    /// Conflicts, requested changes, or a required approval that is missing.
    pub blocked: bool,
    pub needs_approval: bool,
    pub checks_total: u32,
    pub checks_passed: u32,
    pub checks_failed: u32,
    /// Commits of the base branch that are not in this one; only asked for
    /// when a merge may follow.
    pub behind: Option<u64>,
    /// The parents of the head commit; only asked for after an update.
    pub parents: Vec<String>,
}

impl Facts {
    fn green(&self) -> bool {
        self.checks_failed == 0 && self.checks_passed >= self.checks_total
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    Review,
    /// Bring the branch up to date with its base.
    Update,
    Merge,
}

/// Is this card's pull request worth a look? Not while its author works or
/// has mail, and never once the user stopped it.
pub fn wants_look(card: &Card, author: Option<&Agent>) -> bool {
    let green = |pr: &PrInfo| {
        pr.state == "OPEN"
            && pr.checks_failed == 0
            && pr.checks_passed >= pr.checks_total
            && pr.mergeable != "CONFLICTING"
            && pr.review != "CHANGES_REQUESTED"
    };
    !card.is_over()
        && !card.closed
        && !card.review.running
        && card.pr.as_ref().is_some_and(green)
        && author.is_some_and(|a| a.ready && !a.busy && a.inbox.is_empty() && !a.stopped_by_user)
}

/// An update by the app only adds the base branch, so the review still holds
/// for the commit it made.
pub fn carry_over(review: &mut Review, facts: &Facts) {
    if !review.updating || review.head == facts.head {
        return;
    }
    if facts.parents.len() == 2 && facts.parents[0] == review.head {
        review.head = facts.head.clone();
    }
    review.updating = false;
}

/// What to do next for a pull request. `author` is the worker that wrote it.
pub fn next(mode: Mode, review: &Review, facts: &Facts, author: AgentId, now: u64) -> Step {
    if !facts.open || facts.blocked || !facts.green() || review.running {
        return Step::Nothing;
    }
    let reviewed = review.pr == facts.number && review.head == facts.head;
    if !reviewed || review.verdict == Verdict::None {
        return if review.wait_until <= now {
            Step::Review
        } else {
            Step::Nothing
        };
    }
    let may_merge = mode == Mode::Autopilot
        && review.verdict == Verdict::Clean
        && review.by != author
        && !review.refused
        // GitHub moves the branch a moment after it accepts an update.
        && !(review.updating && review.wait_until > now)
        && !facts.needs_approval
        // A new commit's checks may not be listed yet.
        && facts.checks_total >= review.checks
        && facts.mergeable;
    match facts.behind {
        Some(0) if may_merge => Step::Merge,
        Some(_) if may_merge => Step::Update,
        _ => Step::Nothing,
    }
}

/// A guess at the price of a model by its name: lower is cheaper.
fn cost(spec: &ModelSpec) -> u8 {
    let name = spec.model.to_lowercase();
    let has = |part: &str| name.contains(part);
    if has("haiku") || has("flash") || has("nano") || has("-mini") || has("lite") {
        0
    } else if has("opus") || has("fable") || has("-pro") {
        2
    } else {
        1
    }
}

/// The reviewer's model: the cheapest one on the worker list that is not the
/// author's, and the author's only when there is no other.
pub fn pick(workers: &[ModelSpec], author: &ModelSpec) -> ModelSpec {
    workers
        .iter()
        .filter(|spec| !spec.same_model(author))
        .min_by_key(|spec| cost(spec))
        .unwrap_or(author)
        .clone()
}

/// The reviewer's model: the one the user set, or the automatic pick.
pub fn reviewer_model(project: &crate::model::Project, author: &ModelSpec) -> ModelSpec {
    project
        .reviewer_spec
        .clone()
        .unwrap_or_else(|| pick(&project.worker_specs, author))
}

/// How many more turns may start under the project's limit.
pub fn free_slots(max_running: usize, workers_busy: usize, reviewing: usize) -> usize {
    max_running.saturating_sub(workers_busy + reviewing)
}

/// The verdict on the last line of a reviewer's reply, and the rest of it.
pub fn verdict(reply: &str) -> (Verdict, String) {
    let reply = reply.trim();
    let (rest, last) = reply.rsplit_once('\n').unwrap_or(("", reply));
    let last = last
        .trim_matches(|c: char| c.is_whitespace() || "*`.".contains(c))
        .to_uppercase();
    let found = match last.as_str() {
        CLEAN => Verdict::Clean,
        FINDINGS => Verdict::Findings,
        _ => Verdict::Failed,
    };
    let mut rest: String = rest.trim().chars().take(FINDINGS_MOST).collect();
    if rest.is_empty() {
        rest = "See the review comment on the pull request.".to_owned();
    }
    (found, rest)
}

/// Puts a review's findings on the card: they cost one of the same fix tries
/// as failing checks. Returns the task for the author, or None when no try is
/// left. A card the user stopped gets nothing and uses no try.
pub fn fix_task(card: &mut Card, max_fix: u32, found: &str) -> Option<String> {
    if card.fix_attempts >= max_fix {
        card.review.spent = true;
        return None;
    }
    card.fix_attempts += 1;
    let number = card.review.pr;
    Some(format!(
        "The review of pull request #{number} found problems. Read them with `gh pr view {number} --comments`, fix them on your branch, and push.\n\n{found}"
    ))
}

// ---- GitHub ---------------------------------------------------------------

async fn gh(dir: &Path, args: &[&str]) -> Result<String, String> {
    let dir = dir.to_path_buf();
    let base = crate::safe_git::built(move || crate::safe_git::gh(&dir)).await;
    let mut command = tokio::process::Command::from(base);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = command
        .output()
        .await
        .map_err(|error| format!("Could not start `gh`: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

fn read_facts(value: &Value) -> Facts {
    let text = |key: &str| value[key].as_str().unwrap_or_default();
    let mut facts = Facts {
        number: value["number"].as_u64().unwrap_or(0),
        head: text("headRefOid").to_owned(),
        open: text("state") == "OPEN" && value["isDraft"].as_bool() != Some(true),
        mergeable: text("mergeable") == "MERGEABLE",
        needs_approval: text("reviewDecision") == "REVIEW_REQUIRED",
        blocked: text("mergeable") == "CONFLICTING"
            || text("reviewDecision") == "CHANGES_REQUESTED",
        ..Facts::default()
    };
    for check in value["statusCheckRollup"].as_array().into_iter().flatten() {
        facts.checks_total += 1;
        let result = check["conclusion"]
            .as_str()
            .filter(|text| !text.is_empty())
            .or_else(|| check["state"].as_str())
            .unwrap_or_default();
        match result {
            "SUCCESS" | "NEUTRAL" | "SKIPPED" => facts.checks_passed += 1,
            "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED"
            | "STARTUP_FAILURE" => facts.checks_failed += 1,
            _ => {}
        }
    }
    facts
}

async fn look(repo: PathBuf, number: u64, behind: bool, parents: bool) -> Result<Facts, String> {
    let number = number.to_string();
    let fields =
        "number,headRefOid,baseRefName,state,isDraft,mergeable,reviewDecision,statusCheckRollup";
    let out = gh(&repo, &["pr", "view", &number, "--json", fields]).await?;
    let value: Value = serde_json::from_str(&out).map_err(|error| error.to_string())?;
    let mut facts = read_facts(&value);
    if behind {
        let base = value["baseRefName"].as_str().unwrap_or_default();
        let path = format!("repos/{{owner}}/{{repo}}/compare/{base}...{}", facts.head);
        let out = gh(&repo, &["api", &path, "--jq", ".behind_by"]).await?;
        facts.behind = out.trim().parse().ok();
    }
    if parents {
        let path = format!("repos/{{owner}}/{{repo}}/commits/{}", facts.head);
        let out = gh(&repo, &["api", &path, "--jq", ".parents[].sha"]).await?;
        facts.parents = out.lines().map(str::to_owned).collect();
    }
    Ok(facts)
}

async fn update_branch(repo: PathBuf, number: u64) -> Result<(), String> {
    let number = number.to_string();
    gh(&repo, &["pr", "update-branch", &number])
        .await
        .map(|_| ())
}

// ---- The app --------------------------------------------------------------

/// One reviewer turn.
struct Run {
    number: u64,
    handle: iced::task::Handle,
    /// The reviewer's process and everything it starts.
    tree: Tree,
    text: String,
}

/// What is going on right now; none of it is saved.
#[derive(Default)]
pub struct Reviews {
    /// By project and card.
    turns: HashMap<(usize, u64), Run>,
    /// Looks on their way, by their token.
    pub(crate) looking: HashMap<(usize, u64), u64>,
    pub(crate) looked_at: HashMap<(usize, u64), u64>,
    /// Repos where a merge or an update is on its way: one at a time, so
    /// the next one sees the new base.
    merging: HashSet<(usize, usize)>,
    /// Reviewers that were stopped and may not have ended yet.
    ending: Vec<((usize, u64), Tree)>,
}

impl Reviews {
    /// The stopped reviewer of a card, if it has not ended yet. A folder
    /// it may still be in is not removed before.
    pub fn ending_of(&self, pi: usize, card: u64) -> Vec<Tree> {
        self.ending
            .iter()
            .filter(|(key, tree)| *key == (pi, card) && !tree.gone())
            .map(|(_, tree)| tree.clone())
            .collect()
    }

    /// Whether any stopped reviewer is still ending.
    pub fn any_ending(&mut self) -> bool {
        self.ending.retain(|(_, tree)| !tree.gone());
        !self.ending.is_empty()
    }

    /// Reviewer turns running in a project; they count in its limit.
    pub fn running(&self, pi: usize) -> usize {
        self.turns.keys().filter(|key| key.0 == pi).count()
    }

    pub fn any_running(&self) -> bool {
        !self.turns.is_empty()
    }

    /// Ends every reviewer turn, as the app closes.
    pub fn abort_all(&mut self) {
        let running: Vec<(usize, u64)> = self.turns.keys().copied().collect();
        for (pi, card) in running {
            self.abort(pi, card);
        }
    }

    /// Forgets everything, when projects change places.
    pub fn clear(&mut self) {
        let ending = std::mem::take(&mut self.ending);
        *self = Self::default();
        self.ending = ending;
    }

    /// The only way a reviewer's process is stopped: like `App::halt`, it
    /// returns at once. The tree is asked to end and killed later; until it
    /// is gone, `ending_of` lists it.
    pub fn abort(&mut self, pi: usize, card: u64) {
        if let Some(run) = self.turns.remove(&(pi, card)) {
            run.tree.kill();
            run.handle.abort();
            self.ending.retain(|(_, tree)| !tree.gone());
            self.ending.push(((pi, card), run.tree));
        }
        self.looking.remove(&(pi, card));
        self.looked_at.remove(&(pi, card));
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    Looked(usize, u64, u64, Result<Facts, String>),
    Run(usize, u64, u64, RunEvent),
    Updated(usize, usize, u64, Result<(), String>),
    Merged(usize, usize, u64, Result<(), String>),
}

impl App {
    /// Looks at the repo's pull requests that may need a review or a merge.
    pub(crate) fn review_poll(&mut self, pi: usize, repo: usize) -> Task<Message> {
        if self.demo {
            return Task::none();
        }
        let Some(project) = self.state.projects.get(pi) else {
            return Task::none();
        };
        let Some(path) = project.repos.get(repo).map(|r| r.path.clone()) else {
            return Task::none();
        };
        let mut tasks = Vec::new();
        for card in project.cards.iter().filter(|c| c.repo == repo) {
            let key = (pi, card.id);
            let recent = |at: &u64| now() < at + LOOK_EVERY;
            if !wants_look(card, project.agent(card.worker))
                || self.reviews.looked_at.get(&key).is_some_and(recent)
            {
                continue;
            }
            let Some(number) = card.pr.as_ref().map(|pr| pr.number) else {
                continue;
            };
            self.last_turn += 1;
            let token = self.last_turn;
            self.reviews.looking.insert(key, token);
            self.reviews.looked_at.insert(key, now());
            let behind = project.mode == Mode::Autopilot && card.review.verdict == Verdict::Clean;
            let id = card.id;
            tasks.push(Task::perform(
                look(path.clone(), number, behind, card.review.updating),
                move |facts| Message::Review(Msg::Looked(pi, id, token, facts)),
            ));
        }
        Task::batch(tasks)
    }

    /// A lead asks the app to look at a card's pull request now. The app's
    /// own rules then decide what follows, including a review, or in
    /// Autopilot an update or merge of a clean pull request, as polling would.
    /// Looks are at least `LOOK_EVERY` seconds apart.
    pub(crate) fn request_review(
        &mut self,
        pi: usize,
        from: AgentId,
        card_id: u64,
    ) -> Result<Task<Message>, String> {
        if self.demo {
            return Err("There is no GitHub in the demo.".into());
        }
        let project = &self.state.projects[pi];
        let card = crate::card_tools::target(project, from, card_id)?;
        let repo = card.repo;
        if card.is_over() {
            return Err(format!("Card {card_id} is over; reopen it first."));
        }
        if card.pr.is_none() {
            return Err(format!("Card {card_id} has no pull request yet."));
        }
        if card.review.running {
            return Err(format!("Card {card_id} is being reviewed already."));
        }
        let author = project.agent(card.worker);
        if author.is_some_and(|a| a.stopped_by_user) {
            return Err(format!("The user stopped the worker of card {card_id}."));
        }
        if !wants_look(card, author) {
            return Err(format!(
                "Card {card_id} is not ready: its checks must be green and its worker idle."
            ));
        }
        // The same pause as the polling: a lead cannot force a look each call.
        if let Some(at) = self.reviews.looked_at.get(&(pi, card_id))
            && now() < at + LOOK_EVERY
        {
            let ago = now().saturating_sub(*at);
            return Err(format!(
                "Card {card_id} was looked at {ago} seconds ago; try again in {} seconds.",
                LOOK_EVERY - ago
            ));
        }
        Ok(self.review_poll(pi, repo))
    }

    pub(crate) fn on_review(&mut self, message: Msg) -> Task<Message> {
        match message {
            Msg::Looked(pi, card, token, result) => {
                if self.reviews.looking.get(&(pi, card)) != Some(&token) {
                    return Task::none();
                }
                self.reviews.looking.remove(&(pi, card));
                match result {
                    Ok(facts) => self.review_step(pi, card, &facts),
                    Err(error) => {
                        self.notice = Some(format!("GitHub: {error}"));
                        Task::none()
                    }
                }
            }
            Msg::Run(pi, card, number, event) => self.on_review_run(pi, card, number, event),
            Msg::Updated(pi, repo, card, result) => {
                self.reviews.merging.remove(&(pi, repo));
                self.reviews.looked_at.retain(|key, _| key.0 != pi);
                if let Err(error) = result {
                    if let Some(card) = self.card_mut(pi, card) {
                        card.review.updating = false;
                    }
                    self.notice = Some(format!("Could not update the branch: {error}"));
                }
                self.save();
                self.poll_repo(pi, repo)
            }
            Msg::Merged(pi, repo, card, result) => {
                self.reviews.merging.remove(&(pi, repo));
                // Looks sent before this merge saw the old base.
                self.reviews.looking.retain(|key, _| key.0 != pi);
                self.reviews.looked_at.retain(|key, _| key.0 != pi);
                match result {
                    Ok(()) => self.notice = None,
                    Err(error) => {
                        if let Some(card) = self.card_mut(pi, card) {
                            card.review.refused = true;
                        }
                        self.notice = Some(format!("Merge failed: {error}"));
                    }
                }
                self.save();
                self.poll_repo(pi, repo)
            }
        }
    }

    fn card_mut(&mut self, pi: usize, id: u64) -> Option<&mut Card> {
        let project = self.state.projects.get_mut(pi)?;
        project.cards.iter_mut().find(|c| c.id == id)
    }

    /// Acts on fresh facts. The card is checked again: the user may have
    /// stopped or cancelled it while GitHub was being asked.
    fn review_step(&mut self, pi: usize, card_id: u64, facts: &Facts) -> Task<Message> {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        let Some(index) = project.cards.iter().position(|c| c.id == card_id) else {
            return Task::none();
        };
        let author = project.cards[index].worker;
        if !wants_look(&project.cards[index], project.agent(author)) {
            return Task::none();
        }
        let card = &mut project.cards[index];
        carry_over(&mut card.review, facts);
        if card.review.head == facts.head {
            card.review.checks = card.review.checks.max(facts.checks_total);
        }
        let (repo, mode) = (card.repo, project.mode);
        let Some(path) = project.repos.get(repo).map(|r| r.path.clone()) else {
            return Task::none();
        };
        let number = facts.number;
        match next(mode, &card.review, facts, author, now()) {
            Step::Nothing => Task::none(),
            Step::Review => self.start_review(pi, index, facts, path),
            step => {
                if !self.reviews.merging.insert((pi, repo)) {
                    return Task::none();
                }
                if step == Step::Update {
                    card.review.updating = true;
                    card.review.wait_until = now() + UPDATE_WAIT;
                    self.save();
                    Task::perform(update_branch(path, number), move |result| {
                        Message::Review(Msg::Updated(pi, repo, card_id, result))
                    })
                } else {
                    self.notice = Some(format!("Merging #{number}…"));
                    Task::perform(
                        github::merge(path, number, Some(facts.head.clone())),
                        move |result| Message::Review(Msg::Merged(pi, repo, card_id, result)),
                    )
                }
            }
        }
    }

    fn start_review(
        &mut self,
        pi: usize,
        index: usize,
        facts: &Facts,
        path: PathBuf,
    ) -> Task<Message> {
        if self.closing {
            return Task::none();
        }
        let project = &mut self.state.projects[pi];
        let busy = project
            .agents
            .iter()
            .filter(|a| a.busy && matches!(a.role, Role::Worker { .. }))
            .count();
        let card_id = project.cards[index].id;
        // A reviewer stopped a moment ago may still be in the folder; a later
        // look starts this one, as it does when no slot is free.
        if !self.reviews.ending_of(pi, card_id).is_empty() {
            return Task::none();
        }
        if free_slots(project.max_running, busy, self.reviews.running(pi)) == 0 {
            // A later look starts it.
            return Task::none();
        }
        let author = project.cards[index].worker;
        let Some(wrote) = project.agent(author).map(|a| a.spec.clone()) else {
            return Task::none();
        };
        let spec = reviewer_model(project, &wrote);
        let by = project.next();
        let card = &mut project.cards[index];
        card.review = Review {
            pr: facts.number,
            head: facts.head.clone(),
            by,
            checks: facts.checks_total,
            running: true,
            ..Review::default()
        };
        let request = TurnRequest {
            provider: spec.provider,
            model: spec.model.clone(),
            effort: spec.effort.clone(),
            cwd: path,
            session: None,
            prompt: prompts::reviewer(facts.number, card.issue),
            full_access: project.full_access,
            mcp: None,
            plugins: Vec::new(),
        };
        let note = format!(
            "{} is reviewing #{}.",
            words::full_model(&spec),
            facts.number
        );
        if let Some(agent) = project.agent_mut(author) {
            agent.push(Who::System, note);
        }
        project.refresh_cards();
        self.last_turn += 1;
        let number = self.last_turn;
        let tree = Tree::default();
        let (task, handle) = Task::run(runner::run(request, tree.clone()), move |event| {
            Message::Review(Msg::Run(pi, card_id, number, event))
        })
        .abortable();
        let run = Run {
            number,
            handle,
            tree,
            text: String::new(),
        };
        self.reviews.turns.insert((pi, card_id), run);
        self.save();
        task
    }

    fn on_review_run(
        &mut self,
        pi: usize,
        card_id: u64,
        number: u64,
        event: RunEvent,
    ) -> Task<Message> {
        let key = (pi, card_id);
        let Some(run) = self.reviews.turns.get_mut(&key) else {
            return Task::none();
        };
        if run.number != number {
            return Task::none();
        }
        match event {
            RunEvent::Text(text) => {
                run.text.push_str(&text);
                run.text.push('\n');
                Task::none()
            }
            RunEvent::Usage { tokens, .. } => {
                // A reviewer's chat is new, so its count is its own.
                if let Some(card) = self.card_mut(pi, card_id) {
                    card.metrics.used(tokens, false);
                }
                Task::none()
            }
            RunEvent::Finished { error } => {
                let reply = self.reviews.turns.remove(&key).map(|run| run.text);
                self.reviews.looked_at.clear();
                self.finish_review(pi, card_id, &reply.unwrap_or_default(), error);
                let repo = self.card_mut(pi, card_id).map(|c| c.repo);
                let poll = repo.map_or(Task::none(), |repo| self.poll_repo(pi, repo));
                // Mail may wait for the slot that is free now.
                Task::batch([poll, self.after_change(pi)])
            }
            _ => Task::none(),
        }
    }

    /// Records what the reviewer said and sends findings to the author.
    pub(crate) fn finish_review(
        &mut self,
        pi: usize,
        card_id: u64,
        reply: &str,
        error: Option<String>,
    ) {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        let broken = queue::broken_card(project, card_id);
        let max_fix = project.max_fix;
        let Some(card) = project.cards.iter_mut().find(|c| c.id == card_id) else {
            return;
        };
        card.review.running = false;
        if let Some(error) = error {
            let at = now();
            if let Some(limit) = resume::limit(&error, true, at, resume::local_offset()) {
                card.review.head.clear();
                card.review.wait_until = resume::retry_at(limit.reset, at);
            } else {
                self.review_failed(pi, card_id, &error);
            }
            return;
        }
        let (found, rest) = verdict(reply);
        if found == Verdict::Failed {
            self.review_failed(pi, card_id, "the reviewer gave no clear verdict");
            return;
        }
        card.review.verdict = found;
        let (author, repo, pr) = (card.worker, card.repo, card.review.pr);
        let stopped = project.agent(author).is_none_or(|a| a.stopped_by_user);
        if found != Verdict::Findings || stopped || broken {
            return;
        }
        let Some(card) = project.cards.iter_mut().find(|c| c.id == card_id) else {
            return;
        };
        match fix_task(card, max_fix, &rest) {
            Some(task) => project.deliver(author, "system", &task),
            None => {
                if let Some(lead) = project.lead_of(repo).map(|a| a.id) {
                    let text = format!(
                        "PR #{pr}: the review still finds problems and no fix tries are left."
                    );
                    crate::agent_note(project, lead, &text);
                }
            }
        }
    }

    /// A review that crashed or gave no verdict is never taken as clean. The
    /// user is told on the card, in the author's chat and at the top.
    fn review_failed(&mut self, pi: usize, card_id: u64, why: &str) {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        let Some(card) = project.cards.iter_mut().find(|c| c.id == card_id) else {
            return;
        };
        card.review.verdict = Verdict::Failed;
        let (author, pr) = (card.worker, card.review.pr);
        let text = format!(
            "The review of pull request #{pr} failed: {why}. It was not merged. Check it yourself, or push a new commit to have it reviewed again."
        );
        if let Some(agent) = project.agent_mut(author) {
            agent.push(Who::System, text.clone());
        }
        self.notice = Some(text);
    }

    /// The user stopped an agent: reviews of its pull requests end too, and
    /// start over once the user writes to it.
    pub(crate) fn stop_reviews(&mut self, pi: usize, id: AgentId) {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        for card in project.cards.iter_mut().filter(|c| c.worker == id) {
            if card.review.running {
                card.review = Review::default();
            }
            self.reviews.abort(pi, card.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_app;

    const AUTHOR: AgentId = 3;

    fn spec(name: &str) -> ModelSpec {
        ModelSpec::parse(name).unwrap()
    }

    /// An Autopilot app with `many` idle workers, each with a green PR.
    fn app(many: u64) -> App {
        let mut app = test_app();
        let mut project = crate::demo::state().projects.remove(0);
        let card = project.cards[0].clone();
        project.mode = Mode::Autopilot;
        project.max_fix = 3;
        project.queue.clear();
        project
            .agents
            .retain(|a| !matches!(a.role, Role::Worker { .. }));
        project.cards.clear();
        project.next_id = 1000;
        for n in 0..many {
            let (id, worker) = (100 + n, 200 + n);
            let role = Role::Worker { repo: 0, card: id };
            project.agents.push(Agent::new(
                worker,
                format!("worker:{id}"),
                role,
                spec("claude:sonnet"),
                "x".into(),
            ));
            project.cards.push(Card {
                id,
                repo: 0,
                worker,
                merged: false,
                closed: false,
                done: true,
                fix_attempts: 0,
                review: Review::default(),
                pr: Some(PrInfo {
                    number: n + 1,
                    branch: format!("b{n}"),
                    state: "OPEN".to_owned(),
                    review: String::new(),
                    mergeable: "MERGEABLE".to_owned(),
                    checks_total: 1,
                    checks_passed: 1,
                    checks_failed: 0,
                }),
                ..card.clone()
            });
        }
        app.state.projects = vec![project];
        app
    }

    fn facts(head: &str) -> Facts {
        Facts {
            number: 1,
            head: head.to_owned(),
            open: true,
            mergeable: true,
            checks_total: 1,
            checks_passed: 1,
            behind: Some(0),
            ..Facts::default()
        }
    }

    fn clean() -> Review {
        Review {
            pr: 1,
            head: "a".to_owned(),
            verdict: Verdict::Clean,
            by: 9,
            checks: 1,
            ..Review::default()
        }
    }

    fn auto(review: &Review, facts: &Facts) -> Step {
        next(Mode::Autopilot, review, facts, AUTHOR, 100)
    }

    #[test]
    fn a_review_starts_for_a_green_pr_without_one() {
        let none = Review::default();
        for mode in [Mode::AskMe, Mode::Autopilot] {
            assert_eq!(next(mode, &none, &facts("a"), AUTHOR, 100), Step::Review);
        }
        // A new commit needs a new review.
        assert_eq!(auto(&clean(), &facts("b")), Step::Review);
        let red = Facts {
            checks_passed: 0,
            ..facts("a")
        };
        assert_eq!(auto(&none, &red), Step::Nothing);
        let waiting = Review {
            wait_until: 200,
            ..Review::default()
        };
        assert_eq!(auto(&waiting, &facts("a")), Step::Nothing);
    }

    #[test]
    fn only_an_idle_author_with_a_green_pr_is_looked_at() {
        let app = app(1);
        let project = &app.state.projects[0];
        let (card, author) = (&project.cards[0], &project.agents.last().unwrap());
        assert!(wants_look(card, Some(author)));
        let mut busy = (*author).clone();
        busy.busy = true;
        assert!(!wants_look(card, Some(&busy)));
        let mut stopped = (*author).clone();
        resume::user_stopped(&mut stopped);
        assert!(!wants_look(card, Some(&stopped)));
        // A cancelled card's worker is gone.
        assert!(!wants_look(card, None));
        let mut pending = card.clone();
        pending.pr.as_mut().unwrap().checks_passed = 0;
        assert!(!wants_look(&pending, Some(author)));
    }

    #[test]
    fn merging_needs_autopilot_a_clean_review_an_up_to_date_branch_and_green() {
        assert_eq!(auto(&clean(), &facts("a")), Step::Merge);
        let ask = next(Mode::AskMe, &clean(), &facts("a"), AUTHOR, 100);
        assert_eq!(ask, Step::Nothing);
        let behind = Facts {
            behind: Some(2),
            ..facts("a")
        };
        assert_eq!(auto(&clean(), &behind), Step::Update);
        let own = Review {
            by: AUTHOR,
            ..clean()
        };
        assert_eq!(auto(&own, &facts("a")), Step::Nothing);
        for verdict in [Verdict::Findings, Verdict::Failed] {
            let review = Review { verdict, ..clean() };
            assert_eq!(auto(&review, &facts("a")), Step::Nothing);
        }
        let unsure = [
            Facts {
                behind: None,
                ..facts("a")
            },
            Facts {
                mergeable: false,
                ..facts("a")
            },
            Facts {
                needs_approval: true,
                ..facts("a")
            },
            // The new commit's checks are not listed yet.
            Facts {
                checks_total: 0,
                checks_passed: 0,
                ..facts("a")
            },
            Facts {
                checks_failed: 1,
                ..facts("a")
            },
        ];
        for facts in unsure {
            assert_eq!(auto(&clean(), &facts), Step::Nothing, "{facts:?}");
        }
    }

    #[test]
    fn a_review_holds_after_the_apps_own_update_only() {
        let updated = Facts {
            parents: vec!["a".to_owned(), "main".to_owned()],
            ..facts("b")
        };
        let mut review = Review {
            updating: true,
            ..clean()
        };
        // GitHub has not moved the branch yet: no second update.
        let mut asked = Review {
            wait_until: 200,
            ..review.clone()
        };
        let old = Facts {
            behind: Some(1),
            ..facts("a")
        };
        carry_over(&mut asked, &old);
        assert_eq!(auto(&asked, &old), Step::Nothing);
        carry_over(&mut review, &updated);
        assert_eq!(auto(&review, &updated), Step::Merge);
        // The author pushed: a normal commit on top.
        let pushed = Facts {
            parents: vec!["a".to_owned()],
            ..facts("c")
        };
        let mut review = Review {
            updating: true,
            ..clean()
        };
        carry_over(&mut review, &pushed);
        assert_eq!(auto(&review, &pushed), Step::Review);
        // The app did not ask for an update.
        let mut review = clean();
        carry_over(&mut review, &updated);
        assert_eq!(auto(&review, &updated), Step::Review);
    }

    #[test]
    fn the_reviewer_gets_another_and_cheaper_model() {
        let list = [
            spec("claude:sonnet"),
            spec("claude:opus"),
            spec("claude:haiku"),
        ];
        assert_eq!(pick(&list, &list[0]), list[2]);
        assert_eq!(pick(&list, &list[2]), list[0]);
        assert_eq!(pick(&list[..1], &list[0]), list[0]);
    }

    #[test]
    fn a_reviewer_starts_with_the_chosen_model() {
        let mut app = app(1);
        let project = &mut app.state.projects[0];
        project.worker_specs = vec![
            spec("claude:sonnet"),
            spec("claude:opus"),
            spec("claude:haiku"),
        ];
        let author = spec("claude:sonnet");
        // Automatic: the cheapest other model.
        project.reviewer_spec = None;
        assert_eq!(reviewer_model(project, &author), spec("claude:haiku"));
        // Chosen: that model, even the author's own.
        project.reviewer_spec = Some(spec("claude:opus@high"));
        assert_eq!(reviewer_model(project, &author), spec("claude:opus@high"));
        project.reviewer_spec = Some(spec("claude:sonnet"));
        assert_eq!(reviewer_model(project, &author), spec("claude:sonnet"));
    }

    #[test]
    fn another_effort_does_not_make_it_another_model() {
        let author = spec("claude:sonnet");
        let list = [spec("claude:sonnet@high"), spec("claude:opus")];
        assert_eq!(pick(&list, &author), list[1]);
        assert_eq!(pick(&list[..1], &author), author);
    }

    #[test]
    fn the_verdict_is_the_last_line() {
        assert_eq!(
            verdict("No findings\n**VERDICT: CLEAN**\n").0,
            Verdict::Clean
        );
        let (found, rest) = verdict("a.rs:1 breaks.\nVERDICT: FINDINGS");
        assert_eq!(
            (found, rest.as_str()),
            (Verdict::Findings, "a.rs:1 breaks.")
        );
        assert_eq!(verdict("VERDICT: CLEAN\nbut wait").0, Verdict::Failed);
        assert_eq!(verdict("").0, Verdict::Failed);
    }

    #[test]
    fn several_reviews_start_at_once_within_the_limit() {
        let mut app = app(4);
        app.state.projects[0].max_running = 3;
        for card in 100..104 {
            let number = card - 99;
            let facts = Facts {
                number,
                ..facts("a")
            };
            let _ = app.review_step(0, card, &facts);
        }
        assert_eq!(app.reviews.running(0), 3);
        let cards = &app.state.projects[0].cards;
        assert_eq!(cards.iter().filter(|c| c.review.running).count(), 3);
        assert!(cards.iter().all(|c| c.review.by != c.worker));
        assert_eq!(cards[0].review.word(), "Reviewing");
        // A worker's turn takes a place as well.
        assert_eq!(free_slots(3, 1, 2), 0);
        assert_eq!(free_slots(3, 1, 1), 1);
    }

    #[test]
    fn findings_use_the_fix_tries_of_the_card() {
        let mut app = app(1);
        app.state.projects[0].cards[0].review = clean();
        app.state.projects[0].cards[0].fix_attempts = 2;
        let mail = |app: &App| app.state.projects[0].agents.last().unwrap().inbox.len();
        app.finish_review(0, 100, "a.rs:1 breaks.\nVERDICT: FINDINGS", None);
        assert_eq!(app.state.projects[0].cards[0].fix_attempts, 3);
        assert_eq!(mail(&app), 1);
        app.finish_review(0, 100, "Still broken.\nVERDICT: FINDINGS", None);
        // The words stay after the board is worked out again.
        app.state.projects[0].refresh_cards();
        let card = &app.state.projects[0].cards[0];
        assert_eq!(card.fix_attempts, 3);
        assert_eq!(card.review.word(), "Check it: not fixed");
        assert_eq!(mail(&app), 1);
    }

    #[test]
    fn a_failed_review_tells_the_user() {
        let crashed = ("", Some("the tool crashed".to_owned()));
        for (reply, error) in [("Looks fine to me.", None), crashed] {
            let mut app = app(1);
            app.state.projects[0].cards[0].review = clean();
            app.finish_review(0, 100, reply, error);
            app.state.projects[0].refresh_cards();
            let project = &app.state.projects[0];
            let card = &project.cards[0];
            assert_eq!(card.review.word(), "Check it: review failed");
            assert!(app.notice.as_ref().unwrap().contains("Check it yourself"));
            let chat = &project.agent(200).unwrap().transcript;
            assert!(chat.last().unwrap().text.contains("It was not merged"));
            assert_eq!(auto(&card.review, &facts("a")), Step::Nothing);
        }
    }

    #[test]
    fn a_push_after_findings_reviews_the_new_commit_only() {
        let found = Review {
            verdict: Verdict::Findings,
            ..clean()
        };
        assert_eq!(auto(&found, &facts("a")), Step::Nothing);
        assert_eq!(auto(&found, &facts("b")), Step::Review);
    }

    #[test]
    fn stop_and_cancel_win() {
        let mut app = app(2);
        let _ = app.review_step(0, 100, &facts("a"));
        app.stop_by_user(0, 200);
        assert_eq!(app.reviews.running(0), 0);
        let _ = app.review_step(0, 100, &facts("a"));
        assert_eq!(app.reviews.running(0), 0);
        // Findings that arrive anyway start no fix.
        app.finish_review(0, 100, "x\nVERDICT: FINDINGS", None);
        let project = &app.state.projects[0];
        assert!(project.agent(200).unwrap().inbox.is_empty());
        assert_eq!(project.cards[0].fix_attempts, 0);
        app.remove_card(0, 101);
        let _ = app.review_step(0, 101, &facts("a"));
        assert_eq!(app.reviews.running(0), 0);
    }

    #[test]
    fn stop_and_closing_kill_the_reviewers_tree() {
        use crate::runner::tree::tests::{ended, runtime, started};
        let mut app = app(2);
        let _ = app.review_step(0, 100, &facts("a"));
        let _ = app.review_step(0, 101, &facts("a"));
        runtime().block_on(async {
            let (_one, mut first) = started(&app.reviews.turns[&(0, 100)].tree).await;
            let (_two, mut second) = started(&app.reviews.turns[&(0, 101)].tree).await;
            app.stop_by_user(0, 200);
            assert!(ended(&mut first).await);
            let _ = app.update(Message::Quit);
            assert!(ended(&mut second).await);
        });
        assert!(!app.reviews.any_running());
        assert!(!app.state.projects[0].agent(201).unwrap().stopped_by_user);
    }

    #[test]
    fn a_stopped_reviewer_is_listed_until_it_has_ended() {
        use crate::runner::tree::tests::{ended, runtime, started};
        let mut app = app(2);
        let _ = app.review_step(0, 100, &facts("a"));
        let tree = app.reviews.turns[&(0, 100)].tree.clone();
        assert!(app.reviews.ending.is_empty());
        runtime().block_on(async {
            let (_one, mut output) = started(&tree).await;
            app.reviews.abort(0, 100);
            // The abort itself listed the tree it killed.
            assert_eq!(app.reviews.ending.len(), 1);
            assert!(app.reviews.ending_of(0, 101).is_empty());
            assert!(ended(&mut output).await);
            crate::runner::tree::ended(vec![tree.clone()]).await;
            assert!(tree.gone());
            assert!(!app.reviews.any_ending());
            // Forgetting the other state keeps what is listed.
            app.reviews.ending.push(((0, 100), tree.clone()));
            app.reviews.clear();
            assert_eq!(app.reviews.ending.len(), 1);
        });
    }

    /// A reviewer asked for again within the grace of the last one waits.
    #[test]
    fn no_review_starts_while_the_last_one_is_ending() {
        let mut app = app(2);
        let _ = app.review_step(0, 100, &facts("a"));
        let held = Tree::default();
        let _stuck = crate::runner::tree::pretend_stopping(&held);
        app.reviews.abort(0, 100);
        app.reviews.ending.push(((0, 100), held));
        let _ = app.review_step(0, 100, &facts("a"));
        assert!(!app.reviews.turns.contains_key(&(0, 100)));
    }

    #[test]
    fn one_merge_at_a_time_and_none_for_a_stopped_card() {
        let mut app = app(2);
        for card in &mut app.state.projects[0].cards {
            card.review = Review {
                pr: card.pr.as_ref().unwrap().number,
                ..clean()
            };
        }
        let second = Facts {
            number: 2,
            ..facts("a")
        };
        resume::user_stopped(app.state.projects[0].agent_mut(200).unwrap());
        let _ = app.review_step(0, 100, &facts("a"));
        assert!(app.reviews.merging.is_empty());
        let _ = app.review_step(0, 101, &second);
        assert_eq!(app.reviews.merging.len(), 1);
        assert_eq!(app.notice.as_deref(), Some("Merging #2…"));
        resume::user_wrote(app.state.projects[0].agent_mut(200).unwrap());
        app.notice = None;
        let _ = app.review_step(0, 100, &facts("a"));
        assert_eq!(app.notice, None);
    }

    #[test]
    fn a_card_saved_before_reviews_loads() {
        let app = app(1);
        let mut saved = serde_json::to_value(&app.state.projects[0].cards[0]).unwrap();
        assert!(saved.as_object_mut().unwrap().remove("review").is_some());
        let card: Card = serde_json::from_value(saved).unwrap();
        assert_eq!(card.review, Review::default());
    }
}
