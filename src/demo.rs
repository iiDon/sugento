//! Sample data for `sugento --demo`: shows the app with a busy team, without
//! starting any agent or touching saved data. Used for screenshots.

use std::collections::HashMap;

use crate::github::{Detail, Issue};
use crate::plan_view::Msg;
use crate::{App, Message};
use std::path::PathBuf;

use crate::card_tools::{self, Outcome};
use crate::model::{
    Agent, Card, Kind, ModelSpec, PrInfo, Project, Provider, Repo, Role, State, Who, now,
};

/// The model of the demo's mobile team.
const CODEX: &str = "codex:gpt-6.2";

/// A Claude model by name, or another tool's as `codex:gpt-6.2`.
pub(crate) fn spec(model: &str) -> ModelSpec {
    if model.contains(':')
        && let Some(spec) = ModelSpec::parse(model)
    {
        return spec;
    }
    ModelSpec {
        provider: Provider::Claude,
        model: model.to_owned(),
        effort: String::new(),
    }
}

/// Keeps the agents in step with the cards the demo moves around, so each
/// card's state matches its column.
pub fn sync(project: &mut Project) {
    // A card that shows a problem stays a problem: its idle worker is not
    // started again, or the problem would read as the work it is doing.
    let held: Vec<u64> = project
        .cards
        .iter()
        .filter(|card| crate::status::of_card(project, card).is_problem())
        .map(|card| card.id)
        .collect();
    for card in &mut project.cards {
        if let Some(agent) = project.agents.iter_mut().find(|a| a.id == card.worker) {
            if agent.resume.paused_until > crate::model::now() {
                let until = agent.resume.paused_until;
                card.label =
                    crate::status::State::Paused { until }.text(crate::resume::local_offset());
                continue;
            }
            if held.contains(&card.id) {
                continue;
            }
            agent.busy = card.kind == Kind::Working;
            if agent.busy {
                if agent.activity != card.label {
                    agent.activity_at = now();
                    agent.activity = card.label.clone();
                    agent.stage = crate::stage::of(&agent.activity);
                }
                agent.error.clear();
            }
        }
    }
}

/// Whether the demo shows an empty project (`--empty` or `--new`), which
/// then stays still: no task arrives on its own.
pub fn still() -> bool {
    std::env::args().any(|arg| arg == "--empty" || arg == "--new")
}

/// Takes the tasks, the plan and the talk out of a project, for screenshots
/// of its empty states. `new` takes its columns too, as in a project that
/// was just made.
pub fn empty(project: &mut Project, new: bool) {
    project.cards.clear();
    project.queue.clear();
    project
        .agents
        .retain(|agent| !matches!(agent.role, Role::Worker { .. }));
    for agent in &mut project.agents {
        agent.transcript.clear();
        agent.chats.clear();
        agent.busy = false;
        agent.activity.clear();
        agent.error.clear();
    }
    if new {
        project.columns.clear();
    }
}

/// A status report with four lines, for screenshots of the card.
pub fn status_report(agent: &mut Agent) {
    use crate::status_card::{Line, Mark, Report};
    let line = |state, title: &str, link: &str| Line {
        state,
        title: title.to_owned(),
        link: link.to_owned(),
    };
    let report = Report {
        headline: "Gift cards: checkout is in, one question open".to_owned(),
        items: vec![
            line(Mark::Done, "Add the redeem endpoint", "#111"),
            line(Mark::Started, "Gift card expiry job", "#117"),
            line(Mark::Blocked, "Search orders by name", "#130"),
            line(Mark::NeedsYou, "Choose the gift card amounts", "#107"),
        ],
        note: "Search stopped without finishing; the lead will retry it.".to_owned(),
    };
    agent.push(Who::User, "Where are we?");
    let _ = crate::status_card::add(agent, report, now());
}

/// A reply with Rust, JSON and shell code, for screenshots of code blocks.
pub fn code_blocks(agent: &mut Agent) {
    agent.push(Who::User, "How do we check a gift card code?");
    agent.push(
        Who::Agent,
        r#"The API checks the code, then the amount left:

```rust
/// A gift card can pay while it has money left.
pub fn redeem(card: &mut GiftCard, amount: u32) -> Result<u32, Error> {
    if card.expired() {
        return Err(Error::Expired);
    }
    let paid = amount.min(card.balance);
    card.balance -= paid; // never below zero
    Ok(paid)
}
```

It answers with JSON:

```json
{
  "code": "GIFT-7K2Q",
  "balance": 2500,
  "currency": "EUR",
  "expired": false
}
```

Try it from a terminal:

```sh
# Redeem 10 euros from a card
curl -X POST "$API/gift-cards/redeem" \
  -H "Content-Type: application/json" \
  -d '{"code": "GIFT-7K2Q", "amount": 1000}'
```"#,
    );
}

/// A reply with every kind of message text, for screenshots: lists, italics,
/// a quote, a table and links.
pub fn rich_text(agent: &mut Agent) {
    agent.push(Who::User, "What is left before the release?");
    agent.push(
        Who::Agent,
        "Two are *almost* done, one is **blocked**, ***all*** need a look:\n\
         1. Merge the [web pull request](https://github.com/example/shop/pull/112)\n\
         \x20  - check the *gift card* page\n\
         2. Redeem a card in the mobile app\n\
         - Mail [the team](mailto:team@example.com), notes: https://example.com/notes\n\n\
         > Ship it on Friday, not before. *Support is out until then.*\n\n\
         | Task | Owner | State |\n\
         |------|:-----:|------:|\n\
         | Web pull request | Web | **Ready** |\n\
         | Mobile redeem | Mobile | *Testing* |\n\n\
         1. مراجعة طلب الدمج\n\
         2. اختبار بطاقة الهدية",
    );
}

/// A worker's turn that changed files, for screenshots of the "Changed
/// files" block (#97). Gives the id of its entry.
pub fn changed_files(agent: &mut Agent) -> u64 {
    use crate::changes::{Changes, File};
    let file = |path: &str, added, removed, binary| File {
        path: path.to_owned(),
        added,
        removed,
        binary,
    };
    let files = vec![
        file("src/api/gift_cards.rs", 9, 2, false),
        file("src/api/mod.rs", 1, 0, false),
        file("tests/gift_cards.rs", 24, 0, false),
        file("web/public/gift-card.png", 0, 0, true),
    ];
    agent.push(
        Who::Agent,
        "Redeeming now stops at zero, and expired cards are refused. The tests cover both.",
    );
    let changes = Changes {
        from: "4b1d2e7".to_owned(),
        to: Some("9c3a5f0".to_owned()),
        added: files.iter().map(|f| u64::from(f.added)).sum(),
        removed: files.iter().map(|f| u64::from(f.removed)).sum(),
        files,
        more: 0,
    };
    let line = crate::words::changed_files(4, changes.added, changes.removed);
    agent.push(Who::System, line);
    let entry = agent.transcript.last_mut().expect("just added");
    entry.changes = Some(changes);
    entry.id
}

/// The diff the demo shows for any file: there are no folders to read.
pub fn diff() -> crate::changes::Loaded {
    crate::changes::parse_diff(
        "diff --git a/src/api/gift_cards.rs b/src/api/gift_cards.rs
--- a/src/api/gift_cards.rs
+++ b/src/api/gift_cards.rs
@@ -12,9 +12,17 @@ use crate::money::Cents;
 /// A gift card can pay while it has money left.
 pub fn redeem(card: &mut GiftCard, amount: u32) -> Result<u32, Error> {
-    let paid = amount;
-    card.balance -= paid;
+    if card.expired() {
+        return Err(Error::Expired);
+    }
+    let paid = amount.min(card.balance);
+    card.balance -= paid; // never below zero
     Ok(paid)
 }

+/// Cards end a year after they were bought.
+pub fn expires(card: &GiftCard) -> Date {
+    card.bought.add_years(1)
+}
+
 #[cfg(test)]
 mod tests {
",
    )
}

/// A turn in the middle of its work, for screenshots of the live rows.
pub fn live_turn(agent: &mut Agent) {
    agent.busy = true;
    agent.push(Who::User, "Is the checkout ready for gift cards?");
    agent.push(Who::Agent, "I will look at the code and run the tests.");
    let calls = [
        ("1", "Read", "Reading Cart.tsx"),
        ("2", "Read", "Reading coupons.ts"),
        ("3", "Bash", "Running npm test"),
    ];
    let mut lines = Vec::new();
    for (id, name, step) in calls {
        agent.push(Who::Tool, step);
        lines.push(format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"{name}","input":{{}}}}]}}}}"#
        ));
    }
    for (id, failed, content) in [
        ("1", false, "export function Cart({ items }: Props) {"),
        ("2", true, "File does not exist."),
    ] {
        lines.push(format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","is_error":{failed},"content":"{content}"}}]}}}}"#
        ));
    }
    for line in lines {
        for row in crate::stream::parse(&line) {
            crate::stream::add(&mut agent.rows, row);
        }
    }
    agent.activity = "Running npm test".to_owned();
}

/// A question with no yes or no, a failed turn, a task that stopped early and
/// one that is done without a pull request.
fn add_states(project: &mut Project) {
    let cards = [
        (0, "Choose the gift card amounts", Kind::NeedsYou),
        (0, "Send the gift card by email", Kind::NeedsYou),
        (0, "Search orders by name", Kind::NeedsYou),
        (0, "Check the store docs", Kind::Ready),
        (0, "Cache the product images", Kind::Working),
    ];
    for (index, (repo, title, column)) in cards.into_iter().enumerate() {
        let card_id = project.next();
        let worker_id = project.next();
        let mut worker = Agent::new(
            worker_id,
            format!("worker:{card_id}"),
            Role::Worker {
                repo,
                card: card_id,
            },
            // One of them on Codex, so the board shows its mark too.
            spec(if index == 2 { CODEX } else { "sonnet" }),
            PathBuf::new(),
        );
        match index {
            0 => {
                worker.needs_user = true;
                crate::question::ask(
                    &mut worker,
                    project.next(),
                    "Which amounts should the gift cards come in?",
                    vec!["10, 25 and 50".to_owned(), "20, 50 and 100".to_owned()],
                );
            }
            1 => worker.error = "Could not reach the model: the network is down".to_owned(),
            4 => worker.resume.paused_until = now() + 3600,
            _ => {}
        }
        project.agents.push(worker);
        project.cards.push(Card {
            id: card_id,
            repo,
            title: title.to_owned(),
            branch: crate::model::slug(title),
            worktree: PathBuf::new(),
            worker: worker_id,
            issue: Some(100 + card_id),
            pr: None,
            kind: column,
            label: String::new(),
            // These stay put (the demo only moves older ones), apart from the
            // finished one, which must be old enough to count as done.
            updated: if index == 3 {
                now().saturating_sub(600)
            } else {
                now() + 3600
            },
            needs_user: index == 0,
            needs_label: String::new(),
            done: index == 3,
            finished: Some(false),
            last_alert: String::new(),
            fix_attempts: 0,
            merged: false,
            merged_at: 0,
            closed: false,
            reopen_issue: false,
            review: Default::default(),
            told: Vec::new(),
            metrics: Default::default(),
            design: Default::default(),
            marks: Default::default(),
        });
    }
}

/// For `--demo --closed`: closes one card as if its folder was removed, and
/// returns its worker, whose chat stays readable.
pub fn close_one(project: &mut Project) -> Option<u64> {
    let card = project.cards.first_mut()?;
    card.closed = true;
    card.merged = true;
    card.needs_user = false;
    card.pr = None;
    let (worker, title, repo) = (card.worker, card.title.clone(), card.repo);
    let lead = project
        .lead_of(repo)
        .map_or_else(|| "lead".to_owned(), |lead| lead.name.clone());
    let agent = project.agent_mut(worker)?;
    agent.busy = false;
    agent.needs_user = false;
    agent.activity.clear();
    agent.push(Who::From(lead), format!("Your task: {title}."));
    agent.push(Who::Tool, "Reading the code");
    agent.push(
        Who::Agent,
        "I found where the change goes and made the first half. The tests pass so far.",
    );
    project.refresh_cards();
    Some(worker)
}

/// Sample issues for the Plan tab: one epic per repo with the sample cards
/// as its sub-issues, a finished epic and two loose issues.
pub fn issues(project: &Project) -> HashMap<usize, Vec<Issue>> {
    let words = |list: &[&str]| list.iter().map(|word| word.to_string()).collect();
    let mut all: HashMap<usize, Vec<Issue>> = HashMap::new();
    for card in &project.cards {
        let Some(number) = card.issue else { continue };
        let urgency = ["P1 now", "P2 next", "P3 later"][number as usize % 3];
        let area = ["area:shop", "area:payments", "area:email"][card.repo % 3];
        all.entry(card.repo).or_default().push(Issue {
            number,
            title: card.title.clone(),
            open: !card.merged,
            labels: words(&[urgency, area]),
            parent: Some(80 + card.repo as u64),
            prs: card.pr.iter().map(|pr| pr.number).collect(),
            pr_states: card.pr.iter().map(|pr| pr.state.clone()).collect(),
            milestone: Some("v1.2.0".to_owned()),
            ..Issue::default()
        });
    }
    for (repo, list) in &mut all {
        let place = *repo as u64;
        list.push(Issue {
            number: 90 + place,
            title: "Set up the gift card feature flag".to_owned(),
            open: false,
            labels: words(&["P2 next"]),
            parent: Some(80 + place),
            prs: vec![300 + place],
            pr_states: words(&["MERGED"]),
            milestone: Some("v1.2.0".to_owned()),
            ..Issue::default()
        });
        let total = list.len() as u32;
        let done = list.iter().filter(|issue| !issue.open).count() as u32;
        let epic = |number, title: &str, open, sub_total, sub_done| Issue {
            number,
            title: title.to_owned(),
            open,
            labels: words(&["epic"]),
            sub_total,
            sub_done,
            url: format!("https://github.com/example/shop/issues/{number}"),
            milestone: Some("v1.2.0".to_owned()),
            ..Issue::default()
        };
        list.push(epic(80 + place, "Epic: Gift cards", true, total, done));
        list.push(epic(70 + place, "Epic: Sign-in and session", false, 6, 6));
        list.push(Issue {
            number: 60 + place,
            title: "Checkout button is hard to see".to_owned(),
            open: true,
            labels: words(&["P1 now", "area:shop"]),
            milestone: Some("v1.3.0".to_owned()),
            ..Issue::default()
        });
        list.push(Issue {
            number: 50 + place,
            title: "Write down how refunds work".to_owned(),
            open: true,
            labels: words(&["docs"]),
            ..Issue::default()
        });
    }
    all
}

/// For screenshots of the Plan tab: `--unfold` opens the first repo's
/// parents, `--filter` picks a priority and `--issue` opens the side panel.
pub fn plan_options(app: &mut App) {
    let has = |flag: &str| std::env::args().any(|arg| arg == flag);
    let Some(repo) = app.project().and_then(|project| project.repos.first()) else {
        return;
    };
    let repo = repo.path.clone();
    if has("--unfold") {
        let parents = app.issues.get(&0).into_iter().flatten();
        let numbers: Vec<u64> = parents
            .filter(|issue| issue.sub_total > 0)
            .map(|issue| issue.number)
            .collect();
        for number in numbers {
            let _ = app.update(Message::Plan(Msg::Fold(repo.clone(), number)));
        }
    }
    if has("--filter") {
        let msg = Msg::Priority(Some("P1 now".to_owned()));
        let _ = app.update(Message::Plan(msg));
    }
    if has("--issue") {
        let _ = app.update(Message::Plan(Msg::Show(repo.clone(), 80)));
        let detail = Detail {
            body: "## Goal\nShoppers can **buy and spend gift cards**.\n\n- Buy a card at checkout\n- Get the code by email\n- Spend it on a later order".to_owned(),
            comments: vec![(
                "sam".to_owned(),
                "Please start with the checkout. The email can follow.".to_owned(),
            )],
        };
        let _ = app.update(Message::Plan(Msg::Detail(repo, 80, Ok(detail))));
    }
}

/// Gives the project `count` columns (4 to 8) and spreads the cards over
/// them, for screenshots of a board that does not fit.
pub fn columns(project: &mut Project, count: usize) {
    const ALL: [(&str, &str, Kind); 8] = [
        ("Planning", "An agent is reading the issue.", Kind::Working),
        (
            "Writing code",
            "An agent is writing the code.",
            Kind::Working,
        ),
        ("Being tested", "Checks are running.", Kind::InReview),
        ("In review", "Waiting for review.", Kind::InReview),
        ("Waiting for you", "Answer to move it on.", Kind::NeedsYou),
        (
            "Ready to merge",
            "All green; merge when you like.",
            Kind::Ready,
        ),
        ("Releasing", "The release is being built.", Kind::Ready),
        ("Live", "Merged and released.", Kind::Shipped),
    ];
    let picks: &[usize] = match count {
        ..=4 => &[1, 3, 4, 5],
        5 => &[1, 2, 3, 4, 5],
        6 => &[1, 2, 3, 4, 5, 6],
        7 => &[0, 1, 2, 3, 4, 5, 6],
        _ => &[0, 1, 2, 3, 4, 5, 6, 7],
    };
    project.columns = picks
        .iter()
        .zip(1..)
        .map(|(&at, id)| {
            let (name, meaning, kind) = ALL[at];
            crate::model::BoardColumn {
                id,
                name: name.to_owned(),
                meaning: meaning.to_owned(),
                kind,
                shown: true,
                folded: None,
                by_user: false,
            }
        })
        .collect();
    // "Releasing" stays empty, to show a column that collapses by itself.
    for (at, card) in project.cards.iter_mut().enumerate() {
        let of_kind: Vec<u64> = project
            .columns
            .iter()
            .filter(|c| c.kind == card.kind && c.name != "Releasing")
            .map(|c| c.id)
            .collect();
        let over = card.kind;
        card.marks.placed = of_kind
            .get(at % of_kind.len().max(1))
            .map(|&column| crate::card_tools::Placed { column, over });
    }
    project.refresh_cards();
}

/// What the old work folders of the demo take on disk, for Settings.
pub const BUILD_BYTES: u64 = 2_100_000_000;

pub fn state() -> State {
    let repos = ["web", "api", "mobile"];
    let mut project = Project {
        key: crate::model::fresh_key(),
        name: "Acme Store".to_owned(),
        repos: repos
            .iter()
            .map(|name| Repo {
                mcp_approved: None,
                claude_approved: Default::default(),
                github: None,
                name: (*name).to_owned(),
                path: PathBuf::from(format!("C:/code/acme/{name}")),
                seed_folders: Vec::new(),
                seed_off: false,
                seed_from_workers: false,
                managed_seed: false,
                max_workers: match *name {
                    "web" => 5,
                    "api" => 3,
                    _ => 0,
                },
            })
            .collect(),
        agents: Vec::new(),
        cards: Vec::new(),
        chief_spec: spec("fable"),
        worker_specs: vec![spec("haiku"), spec("sonnet")],
        reviewer_spec: None,
        full_access: false,
        sugento_tools_only: false,
        live_session: false,
        next_id: 0,
        last_mail: 0,
        max_running: 5,
        max_fix: 3,
        chief_check_minutes: crate::heartbeat::default_chief_minutes(),
        report_minutes: crate::digest::DEFAULT_REPORT_MINUTES,
        lead_check_minutes: crate::heartbeat::default_lead_minutes(),
        quiet_minutes: crate::resume::default_quiet_minutes(),
        columns: crate::model::default_columns(),
        bad_column_sets: 0,
        profile: Default::default(),
        last_column_id: 0,
        user_order: false,
        suggested: Vec::new(),
        column_time: Default::default(),
        mode: Default::default(),
        queue: Vec::new(),
        talk_in_general: Some(Default::default()),
        open_threads: Default::default(),
        decisions: Vec::new(),
        decided: 0,
        goal: String::new(),
        brief_edits: 0,
    };

    let id = project.next();
    let mut chief = Agent::new(
        id,
        "chief".into(),
        Role::Chief,
        spec("fable"),
        PathBuf::new(),
    );
    chief.push(
        Who::User,
        "Add gift cards: buy one on the web, redeem it in the mobile app.",
    );
    chief.push(Who::Tool, "Reading web/src/checkout/Cart.tsx");
    chief.push(Who::Tool, "Reading api/routes/orders.py");
    chief.push(Who::Tool, "Running gh issue list --label gift-cards");
    chief.push(
        Who::Agent,
        "**Plan**

- **api**: a gift-card model and two endpoints
- **web**: a purchase page at `/gift-cards`
- **mobile**: a redeem screen

I have briefed all three leads. They are opening the GitHub issues now.",
    );
    if let Some(entry) = chief.transcript.last_mut() {
        // As older versions saved them: the screen reads them in words.
        entry.chips = ["told lead:api", "told lead:web", "told lead:mobile"]
            .map(str::to_owned)
            .to_vec();
    }
    chief.push(Who::From("lead:api".into()), "Gift-card endpoints are merged. Web and mobile can build on POST /gift-cards and POST /gift-cards/redeem.");
    chief.push(
        Who::Agent,
        "API is done and merged. Web has one pull request ready for you to merge and one waiting on a design choice. Mobile is still building.",
    );
    chief.push(Who::User, "Write the release checklist.");
    let checks: Vec<String> = (1..=45)
        .map(|n| format!("- Check {n}: buy and redeem a gift card"))
        .collect();
    chief.push(
        Who::Agent,
        format!("**Release checklist**\n{}", checks.join("\n")),
    );
    project.agents.push(chief);
    for (index, name) in repos.iter().enumerate() {
        let id = project.next();
        let mut lead = Agent::new(
            id,
            format!("lead:{name}"),
            Role::Lead { repo: index },
            // The mobile team runs on Codex, so the demo shows more than one tool.
            spec(if index == 2 { CODEX } else { "fable" }),
            PathBuf::new(),
        );
        lead.busy = index == 2;
        project.agents.push(lead);
    }

    // (repo, title, branch, column, label, pr, minutes ago, model)
    let cards: [(usize, &str, &str, Kind, &str, u64, u64, &str); 9] = [
        (
            0,
            "Gift card purchase page",
            "gift-card-purchase",
            Kind::Ready,
            "Mergeable",
            326,
            180,
            "sonnet",
        ),
        (
            0,
            "Pick final card artwork layout",
            "gift-card-artwork",
            Kind::NeedsYou,
            "Input needed",
            322,
            2,
            "haiku",
        ),
        (
            0,
            "Show balance in the header",
            "header-balance",
            Kind::Working,
            "Editing Header.tsx",
            0,
            14,
            "haiku",
        ),
        (
            0,
            "Checkout accepts gift cards",
            "checkout-gift-card",
            Kind::InReview,
            "17/44 passed",
            415,
            18,
            "sonnet",
        ),
        (
            1,
            "Rate-limit the redeem endpoint",
            "redeem-rate-limit",
            Kind::NeedsYou,
            "CI failing",
            320,
            11,
            "haiku",
        ),
        (
            1,
            "Gift card expiry job",
            "gift-card-expiry",
            Kind::InReview,
            "Awaiting review",
            324,
            60,
            "haiku",
        ),
        (
            2,
            "Redeem screen",
            "redeem-screen",
            Kind::Working,
            "Running npm test",
            0,
            18,
            CODEX,
        ),
        (
            2,
            "Scan gift card QR code",
            "scan-qr",
            Kind::Working,
            "Reading Camera.kt",
            0,
            60,
            "haiku",
        ),
        (
            2,
            "Balance widget",
            "balance-widget",
            Kind::NeedsYou,
            "Changes requested",
            331,
            22,
            CODEX,
        ),
    ];
    for (repo, title, branch, column, label, pr, minutes, model) in cards {
        let card_id = project.next();
        let worker_id = project.next();
        let mut worker = Agent::new(
            worker_id,
            format!("worker:{card_id}"),
            Role::Worker {
                repo,
                card: card_id,
            },
            spec(model),
            PathBuf::new(),
        );
        worker.busy = column == Kind::Working;
        worker.activity = label.to_owned();
        worker.stage = crate::stage::of(label);
        worker.activity_at = now().saturating_sub(minutes % 7);
        if label == "Input needed" {
            worker.needs_user = true;
            // One answered receipt above the open question.
            crate::question::ask(
                &mut worker,
                project.next(),
                "May I add a library for image cropping?",
                Vec::new(),
            );
            crate::question::answer(&mut worker, "Allow");
            crate::question::ask(
                &mut worker,
                project.next(),
                "Two layouts fit the design. May I use the wide one and delete the old image files?",
                Vec::new(),
            );
        }
        project.agents.push(worker);
        let failing = label == "CI failing";
        project.cards.push(Card {
            id: card_id,
            repo,
            title: title.to_owned(),
            branch: branch.to_owned(),
            worktree: PathBuf::new(),
            worker: worker_id,
            issue: Some(100 + card_id),
            merged: false,
            merged_at: 0,
            closed: false,
            reopen_issue: false,
            review: Default::default(),
            told: Vec::new(),
            metrics: Default::default(),
            design: Default::default(),
            marks: Default::default(),
            pr: (pr > 0).then(|| PrInfo {
                number: pr,
                branch: branch.to_owned(),
                state: "OPEN".to_owned(),
                review: match label {
                    "Changes requested" => "CHANGES_REQUESTED",
                    "Awaiting review" => "REVIEW_REQUIRED",
                    _ => "",
                }
                .to_owned(),
                mergeable: "MERGEABLE".to_owned(),
                checks_total: if label.ends_with("passed") { 44 } else { 12 },
                checks_passed: if label.ends_with("passed") {
                    17
                } else if failing {
                    11
                } else {
                    12
                },
                checks_failed: u32::from(failing),
            }),
            kind: column,
            label: label.to_owned(),
            updated: now().saturating_sub(minutes * 60),
            needs_user: label == "Input needed",
            needs_label: label.to_owned(),
            done: false,
            finished: Some(false),
            last_alert: String::new(),
            fix_attempts: 3,
        });
    }
    // The Plan page's queue: running, waiting, blocked and done.
    let item = |issue: u64, title: &str| crate::queue::Item {
        issue,
        title: title.to_owned(),
        ..Default::default()
    };
    // These two do not ship by themselves while the demo plays.
    for card in project.cards.iter().skip(1).take(2) {
        project.queue.push(crate::queue::Item {
            card: Some(card.id),
            ..item(card.issue.unwrap_or_default(), &card.title)
        });
    }
    let first = project.queue[0].issue;
    project.queue.extend([
        crate::queue::Item {
            merged: true,
            ..item(98, "Gift card model")
        },
        crate::queue::Item {
            after: vec![first],
            ..item(140, "Gift card receipt email")
        },
        crate::queue::Item {
            after: vec![142],
            ..item(141, "Gift card refunds")
        },
        crate::queue::Item {
            cancelled: true,
            ..item(142, "Refund rules")
        },
    ]);
    // One card for each of the other states.
    add_states(&mut project);
    project.refresh_cards();
    card_talk(&mut project);
    // Two more projects for the sidebar, each with its own repos and a
    // few tasks of the first one.
    let side = |name: &str, repos: [&str; 2], keep: usize| {
        let mut other = project.clone();
        // Its own key: things are found by project key (Ctrl+J, threads).
        other.key = crate::model::fresh_key();
        other.name = name.to_owned();
        other.repos.truncate(2);
        for (repo, name) in other.repos.iter_mut().zip(repos) {
            repo.name = name.to_owned();
        }
        other.cards.retain(|card| card.repo < 2);
        other.cards.truncate(keep);
        let workers: Vec<_> = other.cards.iter().map(|card| card.worker).collect();
        other.agents.retain(|agent| match agent.role {
            Role::Chief => true,
            Role::Lead { repo } => repo < 2,
            Role::Worker { .. } => workers.contains(&agent.id),
        });
        for agent in &mut other.agents {
            if let Role::Lead { repo } = agent.role {
                agent.name = format!("lead:{}", repos[repo]);
            }
        }
        other
    };
    let second = side("Northwind Bank", ["ledger", "portal"], 5);
    let third = side("Pixel Studio", ["editor", "render"], 3);
    State {
        projects: vec![project, second, third],
        current: Some(0),
        scale: 1.0,
        ..State::default()
    }
}
/// Some talk in the threads of two cards, one of them waiting for the user.
fn card_talk(project: &mut Project) {
    let find = |title: &str| {
        project
            .cards
            .iter()
            .find(|c| c.title == title)
            .map(|c| c.id)
    };
    let waiting = find("Pick final card artwork layout");
    let calm = find("Gift card purchase page");
    let Some(chief) = project.agents.iter_mut().find(|a| a.role == Role::Chief) else {
        return;
    };
    let talk = [
        (
            calm,
            Who::Agent,
            "The purchase page is ready to merge. All checks passed.",
        ),
        (
            waiting,
            Who::From("lead:web".into()),
            "Two layouts fit the card artwork. Which one do you want?",
        ),
        (waiting, Who::User, "Show me both."),
        (
            waiting,
            Who::Agent,
            "Layout A is a wide card with the amount on the left. Layout B is a tall card with the amount on top.",
        ),
    ];
    for (card, who, words) in talk {
        if let Some(id) = card {
            chief.push(who, words);
            if let Some(entry) = chief.transcript.last_mut() {
                entry.thread = crate::model::Thread::Card(id);
            }
        }
    }
}

/// `--archived`: the card with calm talk in its thread is merged, so its
/// thread is archived with one quiet line in General.
pub fn archive_one(project: &mut Project) {
    project.archive_threads();
    if let Some(card) = project
        .cards
        .iter_mut()
        .find(|c| c.title == "Gift card purchase page")
    {
        card.merged = true;
        card.kind = Kind::Shipped;
        card.merged_at = now();
        card.label = "Merged".to_owned();
        if let Some(pr) = &mut card.pr {
            pr.state = "MERGED".to_owned();
        }
    }
    project.archive_threads();
}

/// Ends three cards, for screenshots of the done column.
pub fn end_cards(project: &mut Project) {
    let Some(chief) = project.chief().map(|a| a.id) else {
        return;
    };
    let ends = [
        (4, Outcome::Success, "Login page shipped and checked"),
        (0, Outcome::Cancelled, "The user no longer needs it"),
        (1, Outcome::Failed, "The library cannot do this"),
    ];
    for (place, outcome, summary) in ends {
        let Some(id) = project.cards.get(place).map(|c| c.id) else {
            continue;
        };
        if card_tools::finish(project, chief, id, outcome, None, summary).is_ok()
            && let Some(card) = project.cards.iter_mut().find(|c| c.id == id)
        {
            card.kind = Kind::Shipped;
            card.label = summary.to_owned();
        }
    }
}

/// `--retry` and `--edit` (#18): the orchestrator's last answer has Retry in
/// its action bar and the user's last message has Edit, each shown as if
/// hovered with its own flag, and an answer set aside by an earlier Retry is folded
/// above it as "Earlier answer". The demo holds still for the picture.
pub fn retried(project: &mut Project) {
    let Some(chief) = project.agents.iter_mut().find(|a| a.role == Role::Chief) else {
        return;
    };
    chief.busy = false;
    chief.inbox.clear();
    // The long checklist makes way for a short one.
    let keep = chief
        .transcript
        .iter()
        .rposition(|e| e.who == Who::User)
        .unwrap_or(chief.transcript.len());
    chief.transcript.truncate(keep);
    let asked = crate::quote::with_quote(
        "Write the release checklist.",
        "Web has one pull request ready for you to merge",
    );
    chief.push(Who::User, asked.clone());
    chief.push(
        Who::Agent,
        "Release checklist: merge the web pull request, then ship.",
    );
    if let Some(old) = chief.transcript.last_mut() {
        old.replaced = true;
    }
    chief.push(Who::User, asked);
    chief.push(
        Who::Agent,
        "**Release checklist**\n- Merge the web pull request\n- Buy a gift card on staging\n- Redeem it in the mobile app\n- Tag the release",
    );
}

/// `--quote`: in the open chat, a message the user sent earlier with a quote
/// of a reply, then Ctrl+R once, so the agent's last reply waits over the box.
pub fn quote_reply(app: &mut App) {
    let replies = app.replies_here();
    let Some(earlier) = replies.iter().rev().nth(1).or(replies.last()) else {
        return;
    };
    let sent = crate::quote::with_quote("Yes, go ahead with that.", earlier.1);
    let thread = app.open_thread();
    let (Some(at), Some(id)) = (app.state.current, app.selected) else {
        return;
    };
    if let Some(agent) = app.state.projects.get_mut(at).and_then(|p| p.agent_mut(id)) {
        agent.push(Who::User, sent);
        if let Some(entry) = agent.transcript.last_mut() {
            entry.thread = thread;
        }
    }
    let _ = app.update(Message::QuoteReply);
}

/// `--big`: a large, still state for speed checks (`--demo --big`): eight
/// projects, about 400 cards and full chats, without the demo's motion.
pub fn big() -> bool {
    static BIG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *BIG.get_or_init(|| std::env::args().any(|arg| arg == "--big"))
}

/// Why the arguments may not start the app, if `--big` or `--bench` is used
/// without `--demo` (they would touch real data), or `--bench` without `--big`.
pub fn speed_flags_problem(args: &[String]) -> Option<String> {
    let has = |flag: &str| args.iter().skip(1).any(|arg| arg == flag);
    if (has("--big") || has("--bench")) && !has("--demo") {
        return Some("--big and --bench only work with --demo; not starting.".to_owned());
    }
    if has("--bench") && !has("--big") {
        return Some("--bench needs --demo --big; not starting.".to_owned());
    }
    None
}

/// Grows the demo state to the size `big` describes. Each agent's chat is
/// as full as the app keeps one (see `Agent::push`).
pub fn make_big(state: &mut State) {
    const NAMES: [&str; 8] = [
        "Acme Store",
        "Northwind Bank",
        "Pixel Studio",
        "Harbor Health",
        "Juniper Maps",
        "Orbit Games",
        "Summit Travel",
        "Willow School",
    ];
    let base = state.projects[0].clone();
    state.projects = NAMES
        .iter()
        .map(|name| {
            let mut project = base.clone();
            project.key = crate::model::fresh_key();
            project.name = (*name).to_owned();
            let originals = project.cards.clone();
            while project.cards.len() < 50 {
                let mut card = originals[project.cards.len() % originals.len()].clone();
                card.id = project.next();
                card.title = format!("{} {}", card.title, project.cards.len());
                project.cards.push(card);
            }
            for agent in &mut project.agents {
                let count = match agent.role {
                    Role::Chief => 400,
                    Role::Lead { .. } => 200,
                    Role::Worker { .. } => 40,
                };
                for n in 0..count {
                    let (who, text) = big_talk(n);
                    agent.push(who, text);
                }
            }
            project.refresh_cards();
            sync(&mut project);
            project
        })
        .collect();
    state.current = Some(0);
}

/// One message of a long chat: asks, steps, short and long replies.
fn big_talk(n: usize) -> (Who, String) {
    match n % 6 {
        0 => (
            Who::User,
            format!(
                "Can you look at the checkout again? Order {n} still shows the old price after a refresh."
            ),
        ),
        1 => (Who::Tool, format!("Reading web/src/checkout/Cart{n}.tsx")),
        2 => (Who::Tool, "Running npm test -- checkout".to_owned()),
        3 => (
            Who::Agent,
            format!(
                "**Found it** (order {n})\n\nThe cart keeps the price it read when the page opened. \
                 A refresh reads the cached copy, so the new price never shows.\n\n\
                 - **web**: read the price again when the cart opens\n\
                 - **api**: send `Cache-Control: no-store` on `/cart`\n\
                 - **tests**: one for a price that changes while the cart is open\n\n\
                 ```ts\nconst price = await api.get(`/cart/${{id}}/price`, {{ cache: \"no-store\" }});\n\
                 setTotal(price.total);\n```\n\n\
                 I told lead:web and lead:api. Both start now; I will report when the pull requests are up."
            ),
        ),
        4 => (
            Who::From("lead:web".into()),
            format!(
                "Pull request #{} is ready: the cart reads the price again when it opens.",
                100 + n
            ),
        ),
        _ => (
            Who::Agent,
            "Done. The fix is merged and the board is up to date.".to_owned(),
        ),
    }
}
