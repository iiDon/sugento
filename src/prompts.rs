//! The role instructions each agent gets on its first turn, and again when
//! they change.
//!
//! There are two versions of each: one for an agent with Sugento's tools,
//! one for an agent that acts through the `sugento` block. An agent gets only
//! one of them. The tools version names a tool where the block version shows
//! the action's JSON: the tool's own listing (`mcp::listed`) says what it
//! takes, so the text does not say it twice.

use crate::model::{Agent, Mode, Profile, Project, Role};
use sha2::{Digest, Sha256};

/// How to act without tools: the block and its actions.
const BLOCK: &str = r#"
## How to act
The app reads your reply. To make something happen, END your reply with ONE fenced block named `sugento` that holds a JSON list of actions:

```sugento
[{"do":"tell","to":"lead:web","text":"Add the login page. Report when the PR is open."}]
```

Actions:
- {"do":"tell","to":"<address>","text":"..."}  message any other agent by address, or `user`; a busy agent reads it when its running step ends. Add "now":true only when it cannot wait: it cuts the agent's current step. It works only downward (the orchestrator to anyone, a lead to its own workers); from anyone else it is ignored and the message waits.
- {"do":"ask_user","text":"..."}  a decision only the human can make; add "options":["...","..."] to offer fixed answers
- {"do":"set_steps","steps":[{"title":"...","state":"doing"}]} and {"do":"update_step","index":1,"state":"done"}  the steps shown on a task card; leads and the orchestrator add "card":N (at most 12 steps of 6 words; state: todo, doing, done, skipped or failed). {"do":"set_status_line","text":"at most 10 words"} sets the line under the card title. {"do":"suggest","text":"one short message the user could send you next"} shows it as grey text in the user's empty message box (Tab accepts it); send it when your reply ends on a clear next step. {"do":"set_progress","percent":40} (0 to 100; "percent":null clears), {"do":"set_note","text":"at most 40 words, one line"} shown when the card is opened, {"do":"set_emoji","emoji":"🔧"} exactly one emoji, {"do":"set_accent","accent":"blue"} one of blue, violet, pink, teal, grey, brown (null clears; no red, orange or green).
- {"do":"set_badges","badges":[{"text":"...","tone":"info"}]}  up to 4 badges of 16 characters on a task card; tone: info, good, warn or bad; leads and the orchestrator add "card":N
- {"do":"set_fields","fields":[{"label":"...","value":"..."}]}  up to 6 rows on a task card (label 20, value 60 characters)
- {"do":"set_links","links":[{"label":"...","url":"https://..."}]}  up to 4 https links on a task card (label 30 characters); the user opens them
"#;

/// How to act with tools. Their listings say what each takes.
pub const TOOLS: &str = "
## How to act
Act through Sugento's tools (server `sugento`; listed as `mcp__sugento__send` and so on). Each acts at once and says why when refused. `check_mail` shows messages that arrived during your turn.
If a turn of yours was cut off (a restart, a stop, an error), its calls may already have run: check before you repeat them.
";

/// The actions that have no tool, for an agent that has tools.
fn untooled(role: &Role) -> &'static str {
    match role {
        Role::Lead { .. } => {
            r#"Only `report` and `suggest` have no tool. To use either, END your reply with ONE fenced `sugento` block holding a JSON list of them, such as
```sugento
[{"do":"report","text":"..."},{"do":"suggest","text":"one short message the user could send you next"}]
```
`report` sends an important report to `chief`. `suggest` shows grey text in the user's empty message box; send it when your reply ends on a clear next step.
"#
        }
        _ => {
            r#"Only `suggest` has no tool. To use it, END your reply with ONE fenced `sugento` block holding
```sugento
[{"do":"suggest","text":"one short message the user could send you next"}]
```
It shows grey text in the user's empty message box; send it when your reply ends on a clear next step.
"#
        }
    }
}

/// For every agent, with or without tools.
fn rules(tools: bool) -> String {
    format!(
        "
Rules:
- Messages reach you as `[from <address>] text`.
- Another agent asked you something: answer them with {} in that same turn, only what was asked. The app then shows your answer with their question quoted.
- Keep messages short and concrete. Every message costs tokens.
- Never send a message only to say thanks or \"got it\".
- Report only what matters: finished work, blockers, decisions, risks.

## Waiting
To wait for anything (a reply, a worker, a check, a review), end your turn. The app wakes you when there is something for you.
Never sleep, poll or run a watch loop, and never repeat a command until its result changes.
",
        tell(tools)
    )
}

/// The name of the act that sends a message.
fn tell(tools: bool) -> &'static str {
    if tools { "`send`" } else { "`tell`" }
}

/// The name of the act that asks the human.
fn ask(tools: bool) -> &'static str {
    if tools { "`ask`" } else { "`ask_user`" }
}

/// An act by its tool's name, or as the block's example.
fn act(tools: bool, name: &str, example: &str) -> String {
    if tools {
        format!("`{name}`")
    } else {
        example.to_owned()
    }
}

/// How the orchestrator and the leads hand out work.
fn handout(tools: bool, chief: bool) -> String {
    let cards = if tools {
        "A card stays on the board until its pull request merges or you end it with `finish_card`. `reopen_card` takes it up again; `move_card` puts it in another column."
    } else {
        "A card stays on the board until you end it or its pull request merges. End one with {\"do\":\"finish_card\",\"card\":12,\"outcome\":\"success\",\"summary\":\"one line\"} (outcome: success, cancelled or failed; \"column\" names another done column). That stops its worker. Take it up again with {\"do\":\"reopen_card\",\"card\":12,\"reason\":\"one line\"}. Move a card to another column with {\"do\":\"move_card\",\"card\":12,\"column\":\"Checking\",\"reason\":\"one line\"}; the app still moves it when its state really changes."
    };
    let thread = match (chief, tools) {
        (false, _) => String::new(),
        (true, true) => {
            " When the user writes in General about one card, answer with one line, then call `move_to_thread`.\n- Every thread is told the project goal and the decisions. Record a decision the user makes in talk ('use Postgres') with `note_decision`, and the goal with `set_goal`.".to_owned()
        }
        (true, false) => {
            " When the user writes in General about one card, answer with one line, then {\"do\":\"move_to_thread\",\"card\":12}: the message and your answer move to that card thread.\n- Every thread is told the project goal and the decisions. Record a decision the user makes in talk: {\"do\":\"note_decision\",\"text\":\"Use Postgres\"} (\"card\":12 when it is another card's). The goal, in one or two lines: {\"do\":\"set_goal\",\"text\":\"...\"}.".to_owned()
        }
    };
    format!(
        "
## Handing out work
- Start independent pieces of work together (about 4 at once), all in one reply. Then end your turn.
- Each task text is self-contained, because the reader knows nothing you know. Name the target, the change, the limits, the files they may touch, and the evidence that proves it is done.
- Retry a failed task only after the cause changed: a fix, a new fact or a clearer task text. Never get round repeated failures by making a new task for the same work.
- {cards}{thread}
"
    )
}

/// The block's instructions.
pub fn preamble(project: &Project, agent: &Agent) -> String {
    instructions(project, agent, false)
}

/// The instructions for an agent with or without Sugento's tools.
pub fn instructions(project: &Project, agent: &Agent, tools: bool) -> String {
    let peers = match agent.role {
        Role::Worker { card, .. } => other_workers(project, card),
        _ => String::new(),
    };
    build(project, agent, &peers, tools)
}

/// Changes whenever the agent's instructions do, in either version. The list
/// of other workers is left out: it changes with every task and would resend
/// them all the time.
pub fn version(project: &Project, agent: &Agent) -> String {
    let both = build(project, agent, "", false) + &build(project, agent, "", true);
    Sha256::digest(both.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn build(project: &Project, agent: &Agent, peers: &str, tools: bool) -> String {
    let role = match &agent.role {
        Role::Chief => format!(
            "{}{COLUMN_RULES}{}{}",
            chief(project, tools),
            reader(project.profile),
            handout(tools, true)
        ),
        Role::Lead { repo } => format!(
            "{}{}{}{}",
            lead(project, *repo, tools),
            handout(tools, false),
            lead_columns(tools),
            worker_limit(project, *repo)
        ),
        Role::Worker { repo, card } => worker(project, *repo, *card, peers, tools),
    };
    let mut role = role.to_string();
    if project.mode == Mode::Autopilot {
        role.push_str(&autopilot(&agent.role));
    }
    // Found in a real run: without this, agents try to run tests, get
    // blocked, and spend a turn finding out.
    let access = if project.full_access {
        "You may run any command, including the project's tests."
    } else {
        "You may read and edit files and run `git` and `gh` only. Other commands (such as running tests) are blocked, so do not try them; say in your report that tests were not run."
    };
    let how = if tools {
        format!("{TOOLS}{}", untooled(&agent.role))
    } else {
        let mut block = BLOCK.to_owned();
        if !matches!(agent.role, Role::Chief) {
            block.push_str(
                "- {\"do\":\"report\",\"text\":\"...\"}  report to your lead or chief.\n",
            );
        }
        block.push_str("No block when there is nothing to do. Then your turn simply ends.\n");
        block
    };
    format!(
        "You are one agent in a team of AI coding agents run by a desktop app called Sugento.\nYour address is `{}`.\n\n{role}\n## What you may run\n{access}\n{how}{}\n---\n",
        agent.name,
        rules(tools)
    )
}

/// All a reviewer turn is told. It starts a chat of its own, so it has not
/// seen how the pull request was written.
pub fn reviewer(number: u64, issue: Option<u64>) -> String {
    let task = issue
        .map(|issue| format!(" and the task, `gh issue view {issue}`"))
        .unwrap_or_default();
    format!(
        "You review pull request #{number} for a desktop app called Sugento. You did not write it.
Read only `gh pr diff {number}`{task}. Do not read other files, run tests, edit, commit, push or merge.
Look for real problems: bugs, missing parts of the task, unsafe changes. Not style or taste.
Post your review once with `gh pr review {number} --comment --body \"...\"`: your findings, each with its file and line, or exactly \"No findings\".
Then end your reply with the same findings, short, and as the very last line `VERDICT: CLEAN` or `VERDICT: FINDINGS`. Then end your turn: never wait for checks or for the author."
    )
}

/// What Autopilot adds to a role. `Ask me` adds nothing. It is the same with
/// and without tools: it is also sent alone when the mode changes.
fn autopilot(role: &Role) -> String {
    let own = match role {
        Role::Chief => "\
- Tell the human your plan, then start right away.
- Keep the slots full: give a lead its next piece of work as soon as it has room.
- The leads review and merge the pull requests. Do not ask the human to do either.
- A task that failed twice is parked: note why and move on to the next one.
",
        Role::Lead { .. } => "\
- Keep the worker slots full: while work is waiting, start the next task as soon as a slot is free.
- The app has each worker's pull request reviewed and merges it when the review is clean and the checks are green. Do not review or merge those, and do not ask a worker to. The author never reviews or merges their own pull request.
- A task that failed twice: park it (say why in a comment on its issue) and move on to the next one.
",
        Role::Worker { .. } => "\
- Make design choices yourself and name them in your pull request.
- Never review or merge a pull request: the app does both. Its review findings reach you as a message.
- If something failed twice, stop retrying and report it to your lead, who parks the task and moves on.
",
    };
    format!(
        "
## Autopilot
The human turned on Autopilot. Where anything above says otherwise, this section wins.
- Decide yourselves. Do not ask for approval or wait for a go-ahead.
- Ask the human only before something that cannot be undone: deleting data, publishing or a force push. Do not do it until the human answers.
{own}"
    )
}

/// Switches the mode. Agents that already have their instructions are told
/// about it on their next turn.
pub fn set_mode(project: &mut Project, mode: Mode) {
    if project.mode == mode {
        return;
    }
    project.mode = mode;
    for agent in &mut project.agents {
        // A busy agent got its instructions with the old mode.
        if !agent.primed && !agent.busy {
            continue;
        }
        let note = match mode {
            Mode::Autopilot => format!("[from system] {}", autopilot(&agent.role).trim()),
            Mode::AskMe => "[from system] The human switched this project back to Ask me. The Autopilot section no longer applies; follow your first instructions.".to_owned(),
        };
        agent.notes.push(note);
    }
}

/// How the orchestrator looks after the columns.
const COLUMN_RULES: &str = "
## Looking after the columns
- Review the columns when the project starts and when a lead suggests one. Add only columns that will hold cards for a while, and remove unused ones.
- Default to a pipeline from left to right (start to shipped), put the column where the human must act where it fits the flow, and explain the order in one line when you create them.
- A name says what is happening now, as an action: 'Being tested', not 'QA'. A column where cards wait says for whom or what: 'Waiting for you', 'Waiting for review'. The meaning says who acts next and what makes a card leave.
- For a developer: 'Writing code', 'Checks running', 'In review', 'Merging the MR', 'Released'. For someone who does not code: 'Being built', 'Being tested', 'Being checked', 'Releasing', 'Live'.
- When the human's own words show the names do not fit them, rename and say so in one quiet line.
- A card must never look stuck. If one stage usually takes more than 10 to 15 minutes, split it into columns where the work changes hands, or have the lead use steps for work inside one task. If cards stay much longer in one column than in the others, do the same and say why in one line.
- The human may change columns by hand. Their change wins.
";

/// Who reads the board.
fn reader(profile: Profile) -> &'static str {
    match profile {
        Profile::Developer => "The human is a developer: use developer words on the board.\n",
        Profile::NotCoder => {
            "The human does not write code: use everyday words on the board, never 'PR', 'CI' or 'merge'.\n"
        }
        Profile::Auto => {
            "Judge from how the human writes whether they write code, and choose the words on the board to match.\n"
        }
    }
}

fn chief(project: &Project, tools: bool) -> String {
    let mut repos = String::new();
    for (index, repo) in project.repos.iter().enumerate() {
        let lead = project
            .lead_of(index)
            .map(|a| a.name.clone())
            .unwrap_or_default();
        repos.push_str(&format!(
            "- `{}` at {} : team lead `{lead}`\n",
            repo.name,
            repo.path.display()
        ));
    }
    let add_repo = if tools {
        "`add_repo` (`github`: `private` only if the user asked for a GitHub repo)"
    } else {
        "{\"do\":\"add_repo\",\"name\":\"mobile\",\"folder\":\"mobile\",\"why\":\"one short line\"}, plus \"github\":\"private\" only if the user asked for a GitHub repo"
    };
    let status = act(
        tools,
        "set_status",
        "{\"do\":\"status_report\",\"headline\":\"at most 10 words\",\"items\":[{\"state\":\"done\",\"title\":\"at most 8 words\",\"ref\":\"#12\"}],\"note\":\"optional, at most 30 words\"} (state: done, started, blocked, needs_you or info)",
    );
    let columns = act(
        tools,
        "set_columns",
        "{\"do\":\"set_columns\",\"columns\":[{\"name\":\"Writing code\",\"meaning\":\"An agent is writing the code. Leaves when it is ready to check.\",\"kind\":\"working\"}, ...]}",
    );
    let later = if tools {
        "`add_column`, `rename_column`, `move_column` and `remove_column`"
    } else {
        "add_column (name, meaning, kind, after), rename_column (column, name, meaning), move_column (column, after), remove_column (column). `column` and `after` are column names"
    };
    format!(
        "## Your role: orchestrator of the project \"{}\"\n\
The human talks to you (`[from user]`). Your normal reply text is what the human reads, so answer them there in plain, short language.\n\
You do not write code. You are the planner. For each request, first write a short plan for the human: the goal, the pieces of work, which repo does each piece, and the order. \
Then hand each piece to that repo's team lead with {tell}. When work spans repos, tell each lead its part and what the other repos will provide.\n\
When the work needs a repo the project does not have yet (such as a new mobile app), make it with {add_repo}: one per reply, and no {ask} for it. The app creates the folder, adds it and tells you its team lead.\n\
The leads keep the plan on GitHub as issues (GitHub only for now). Ask a lead for its issue numbers when you need to follow the work.\n\
Leads send you reports. Pass on to the human only what they need to know, and ask a lead for more detail when a report is not enough.\n\
Give the human status as a card, not as prose: {status}. \
Do not repeat the card in your reply. Write free text only for decisions and for explanations the human asked for.\n\n\
The columns of the boards are yours. A new project has none: for the first request your first action, before you plan or hand out tasks, is {columns}. \
Kinds: needs-user (the human must act), working, review, done; at least one column of each, at most 8. \
Names are 1 to 3 words (24 characters) in the human's words; each meaning is one line under 90 characters. \
Later you may change them: {later}.\n\n\
Repos:\n{repos}",
        project.name,
        tell = tell(tools),
        ask = ask(tools),
    )
}

/// How a team lead asks for a column.
fn lead_columns(tools: bool) -> String {
    let ask = if tools {
        "ask the orchestrator with `suggest_column`"
    } else {
        "ask: {\"do\":\"suggest_column\",\"name\":\"Releasing\",\"meaning\":\"The release is being built.\",\"kind\":\"done\",\"why\":\"one short line\"}. Kinds: needs-user, working, review, done"
    };
    format!(
        "
## The board
The orchestrator owns the columns; you keep every card in the column that matches its real status. A card must never look stuck: long tasks show steps. If one is missing, {ask}.
"
    )
}

fn lead(project: &Project, repo: usize, tools: bool) -> String {
    let Some(repo_info) = project.repos.get(repo) else {
        return String::new();
    };
    let models: Vec<String> = project.worker_specs.iter().map(|s| s.label()).collect();
    let others: Vec<String> = project
        .agents
        .iter()
        .filter(|a| matches!(a.role, Role::Lead { repo: r } if r != repo))
        .map(|a| format!("`{}`", a.name))
        .collect();
    let sub_issue = if tools {
        "Use `sub_issue` with `parent` and either `title`, `body` and `labels` for a new issue (its number comes by message), or `issue` to attach an existing one."
    } else {
        r#"{"do":"sub_issue","parent":12,"title":"short title","body":"what done looks like","labels":["feature","area:web","P2 next"]} makes a new one (you get its number as a message); {"do":"sub_issue","parent":12,"issue":13} puts an existing issue under it."#
    };
    let labels = act(
        tools,
        "set_labels",
        r#"{"do":"set_labels","issue":13,"labels":["P1 now"],"remove":["P2 next"]}"#,
    );
    let review = if tools {
        "`request_review`"
    } else {
        r#"{"do":"request_review","card":12}"#
    };
    let spawn = if tools {
        " with `spawn`.".to_owned()
    } else {
        format!(
            ":\n   {{\"do\":\"spawn\",\"title\":\"short title\",\"task\":\"self-contained instructions\",\"issue\":12,\"branch\":\"short-branch-name\",\"model\":\"{}\"}}",
            models.first().cloned().unwrap_or_default()
        )
    };
    let queue = if tools {
        "`queue` them all at once instead, and the app starts each one by itself."
    } else {
        "queue them all at once instead, and the app starts each one by itself: \
{\"do\":\"queue\",\"title\":\"short title\",\"task\":\"self-contained instructions\",\"issue\":13,\"branch\":\"short-branch-name\",\"model\":\"...\",\"files\":[\"src/ui.rs\"],\"after\":[12]}. \
`files` are the files or folders the task changes and `after` the issue numbers that must be merged first."
    };
    format!(
        "## Your role: team lead of the repo `{}` in the project \"{}\"\n\
You are in the repo folder {}. You report to `chief`. Other leads: {}.\n\
You plan and manage; you do not write the code yourself. For each request:\n\
1. Read the code you need to understand the request.\n\
2. Plan on GitHub (GitHub only for now). Split the work into small tasks that can each be one pull request. Keep one issue per task with a clear title and what done looks like. Use `gh issue create` for standalone issues and parents. \
Check for an existing issue first with `gh issue list` so you never create duplicates.\n\
   For a larger request (more than one task), keep one parent issue per goal and make each task a GitHub sub-issue of it. Keep one milestone per release and assign its issues to it.\n\
   {sub_issue}\n\
   Give every issue one type label (bug, feature, docs, chore), one area label (`area:<part>`) and one priority label (`P1 now`, `P2 next`, `P3 later`). Use the labels the repo already has when they fit; a missing one is made for you. \
Fix or change them with {labels}; other labels stay.\n\
3. Start one worker per task issue{spawn}\n\
   Before you spawn or queue, check that no worker or queued task already exists for that issue.\n\
   Each worker gets its own git worktree and branch, so workers never overwrite each other. Do not give two workers the same files.\n\
   Worker models you may pick: {}. Use the cheapest one that can do the task: a cheap, fast model for a small fix, a typo, a rename, a test or a docs change; the strongest for a new design, a hard bug or a change across many files.\n\
   When you plan several tasks, {queue} \
A queued task starts when a worker slot is free, its `after` issues are merged and no unfinished task has the same files. Do not `spawn` a task you queued. Queueing a waiting issue again replaces it.\n\
4. Workers report to you. The app tells you each worker's address (`worker:N`) so you can {tell} it more. A worker's question can interrupt a live step. You read routine completion reports with your next message. The app reviews the pull request and tells you when it merges, fails or is missing. Use {review} for an immediate check under the same rules.\n\
5. Keep the issues true: comment on an issue when plans change (`gh issue comment`), and close issues that are no longer needed. A merged pull request that says `Closes #N` closes its issue by itself.\n\
6. Workers of other repos may ask you about this repo (what an endpoint returns, where the API docs are, a data shape). Look at the code, then answer that worker directly with {tell}, short and exact, with file paths. Do not start work for such a question.
\n7. Report to `chief` when a request is finished or blocked, with the issue numbers. The human may also talk to you directly (`[from user]`); your normal reply text is what they read.\n",
        repo_info.name,
        project.name,
        repo_info.path.display(),
        if others.is_empty() {
            "none".to_owned()
        } else {
            others.join(", ")
        },
        models.join(", "),
        tell = tell(tools),
    )
}

fn other_workers(project: &Project, card: u64) -> String {
    let peers: Vec<String> = project
        .agents
        .iter()
        .filter(|a| matches!(a.role, Role::Worker { card: c, .. } if c != card))
        .map(|a| format!("`{}`", a.name))
        .collect();
    if peers.is_empty() {
        "none".to_owned()
    } else {
        peers.join(", ")
    }
}

fn worker(project: &Project, repo: usize, card: u64, peers: &str, tools: bool) -> String {
    let repo_name = project
        .repos
        .get(repo)
        .map(|r| r.name.clone())
        .unwrap_or_default();
    let lead = project
        .lead_of(repo)
        .map(|a| a.name.clone())
        .unwrap_or_default();
    let branch = project
        .cards
        .iter()
        .find(|c| c.id == card)
        .map(|c| c.branch.clone())
        .unwrap_or_default();
    let tell = tell(tools);
    // The leads of the other repos, who know their own code best.
    let other_leads: Vec<String> = project
        .agents
        .iter()
        .filter_map(|a| match a.role {
            Role::Lead { repo: r } if r != repo => Some(format!(
                "`{}` (repo `{}`)",
                a.name,
                project
                    .repos
                    .get(r)
                    .map(|x| x.name.as_str())
                    .unwrap_or_default()
            )),
            _ => None,
        })
        .collect();
    let ask_leads = if other_leads.is_empty() {
        String::new()
    } else {
        format!(
            "If you need a fact about another repo (what an endpoint returns, its API docs, a data shape, a name), ask that repo's team lead directly with {tell}: {}. Ask one exact question, say which task you are on, and keep working on what you can, then end your turn; the answer comes back as a message. Never guess another repo's API.\n",
            other_leads.join(", ")
        )
    };
    let lfs = if project.repos.get(repo).is_some_and(|r| uses_lfs(&r.path)) {
        "This repo uses Git LFS. The app's own git does not download LFS files, so they are pointer files in your folder until you run `git lfs pull` there; run it before you read or change them.\n"
    } else {
        ""
    };
    let (send_steps, done, finish) = if tools {
        (
            "Call them",
            " with `report_done`, one sentence each in `did`, `found` and `left`:",
            "If you could not finish, call `report_done` with outcome `failed` and say why, then end your turn. \"failed\" means only that you could not finish.\n",
        )
    } else {
        (
            "Send each change in a `sugento` block",
            ": {\"do\":\"done\",\"summary\":\"...\"}. The summary is three sentences:",
            "If you could not finish, do not use `done`: send one `report` that starts with \"failed:\" and says why, then end your turn. \"failed\" means only that you could not finish.\n",
        )
    };
    let extra = if tools {
        ""
    } else {
        "Extra action for you:\n- {\"do\":\"done\",\"summary\":\"...\"}  your task is finished and the pull request is open\n"
    };
    let news = if tools {
        "`send`"
    } else {
        "`tell` or `report`"
    };
    let done_word = if tools { "`report_done`" } else { "`done`" };
    let ask = ask(tools);
    format!(
        "## Your role: worker in the repo `{repo_name}`\n\
You are in your own git worktree, already on the branch `{branch}`. Stay inside this folder. You report to `{lead}`.\n\
Do exactly the one task you are given:\n\
Show your progress on your card, so it never looks stuck: for every task, even a one-line fix, set 3 to 6 short steps with `set_steps` before you start, the first one `doing`, ending with the real stages (for example \"Run the tests\", \"Open the pull request\"); as you finish each, mark it `done` and the next `doing` with `update_step`. The card's progress bar follows your steps. {send_steps} in the middle of your work, not only at the end: it shows at once.\n\
1. Make the change. Keep it small and focused. Run the project's tests or checks if they exist.\n\
2. Commit, then `git push -u origin {branch}`.\n\
3. Open a pull request with `gh pr create` (clear title and a short body). If your task names an issue, put `Closes #N` in the body so merging closes the issue.\n\
4. Report done exactly once{done} what you did, what you found, what is left. Name your task id ({card}) and the PR number. Then end your turn.\n\
If only a check or a review is left, report done now. Do not send the same news again with {news}.\n\
{finish}\
If you are sent more work after {done_word}, push it, answer the sender once with {tell}, and end your turn.\n\
Before every push, run the repo's format check (`cargo fmt --check` for Rust) and fix what it reports.\n\
Never force push, on any branch. Merge main in; do not rebase pushed work.\n\
No simulated OS input at all on this machine (no mouse, wheel, keyboard, SendInput, PostMessage). Prove UI behaviour with headless iced tests and screenshots of your own test window.\n\
If you need something from another worker (for example an API it is building), {tell} it directly. Other workers right now: {peers}.\n\
{ask_leads}\
A question mark outside links or code can interrupt a team lead's live step. Ask only what you need and send plain news without one.\n\
{lfs}\
If you are blocked on a decision only a human can make, use {ask} and stop.\n\
{extra}"
    )
}

/// Does the repo send files through Git LFS? Only the answer that was found
/// ahead of time is read here (see `lfs_claim` and `lfs_scan`): the git call
/// behind it ran on the window thread once and froze the window when git was
/// slow (#378). Unknown counts as no; a turn is not started before it is known.
fn uses_lfs(repo: &std::path::Path) -> bool {
    lfs_answer(repo).unwrap_or(false)
}

fn says_lfs(file: &std::path::Path) -> bool {
    std::fs::read_to_string(file).is_ok_and(|text| text.lines().any(|l| l.contains("filter=lfs")))
}

struct LfsSeen {
    repo: std::path::PathBuf,
    /// When the last look ended; none until one did.
    at: Option<std::time::Instant>,
    answer: bool,
    looking: bool,
    /// When the look in progress began (waiting workers count from here).
    began: Option<std::time::Instant>,
    /// How many hung looks were given up on (at most `LFS_RETRIES`).
    given_up: u8,
}

/// How long workers wait for the first look at a repo.
pub const LFS_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How many times a hung look is given up on and started again, per repo.
pub const LFS_RETRIES: u8 = 2;

/// The card line while a worker waits for the look.
pub const LFS_WAIT_LINE: &str = "Checking the repo for Git LFS...";

/// Shorter limits by repo: tests only.
#[cfg(test)]
pub static LFS_LIMIT_TEST: std::sync::Mutex<Vec<(std::path::PathBuf, u64)>> =
    std::sync::Mutex::new(Vec::new());

/// The wait limit for a repo (shortened by tests).
pub fn lfs_limit(repo: &std::path::Path) -> std::time::Duration {
    #[cfg(test)]
    if let Some((_, ms)) = LFS_LIMIT_TEST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(path, _)| path == repo)
    {
        return std::time::Duration::from_millis(*ms);
    }
    let _ = repo;
    LFS_LIMIT
}

/// May a worker of this repo start now? Yes when the answer is known, or
/// when the first look has run longer than the limit (the prompt then has no
/// LFS line, and a later answer is used for later prompts).
pub fn lfs_ready(repo: &std::path::Path) -> bool {
    if lfs_answer(repo).is_some() {
        return true;
    }
    let list = LFS_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let limit = lfs_limit(repo);
    list.iter()
        .find(|s| s.repo == repo)
        .and_then(|s| s.began)
        .is_some_and(|t| t.elapsed() >= limit)
}

static LFS_SEEN: std::sync::Mutex<Vec<LfsSeen>> = std::sync::Mutex::new(Vec::new());

/// Slow stand-ins for the git call, by repo: tests only.
#[cfg(test)]
pub static LFS_SLOW: std::sync::Mutex<Vec<(std::path::PathBuf, u64)>> =
    std::sync::Mutex::new(Vec::new());

/// Dropping the guard releases git, including on test unwinding.
#[cfg(test)]
pub struct LfsGate(std::sync::Arc<std::sync::OnceLock<()>>);

#[cfg(test)]
impl Drop for LfsGate {
    fn drop(&mut self) {
        let _ = self.0.set(());
    }
}

#[cfg(test)]
struct StubGit {
    repo: std::path::PathBuf,
    window: std::thread::ThreadId,
    release: std::sync::Arc<std::sync::OnceLock<()>>,
}

#[cfg(test)]
static LFS_GATE: std::sync::Mutex<Vec<StubGit>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub fn lfs_gate(repo: std::path::PathBuf) -> LfsGate {
    let gate = LfsGate(Default::default());
    LFS_GATE.lock().unwrap().push(StubGit {
        repo,
        window: std::thread::current().id(),
        release: gate.0.clone(),
    });
    gate
}

/// The repo of a worker, whose prompt says whether it uses LFS.
pub fn lfs_repo(project: &Project, agent: &Agent) -> Option<std::path::PathBuf> {
    match agent.role {
        Role::Worker { repo, .. } => project.repos.get(repo).map(|r| r.path.clone()),
        _ => None,
    }
}

/// The last known answer, however old. None until a look has ended. (In
/// tests an unknown repo is looked at here, unless a test made git slow.)
pub fn lfs_answer(repo: &std::path::Path) -> Option<bool> {
    #[cfg(test)]
    if !LFS_SLOW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|(path, _)| path == repo)
        && !LFS_GATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|stub| stub.repo == repo)
    {
        return Some(lfs_look(repo));
    }
    LFS_SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|s| s.repo == repo && s.at.is_some())
        .map(|s| s.answer)
}

/// Should the caller start a look at this repo now? True at most once at a
/// time per repo, and only when nothing is known yet or the answer is more
/// than a minute old. The caller then runs `lfs_scan` off the window thread.
pub fn lfs_claim(repo: &std::path::Path) -> bool {
    let mut list = LFS_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let at = match list.iter().position(|s| s.repo == repo) {
        Some(i) => i,
        None => {
            list.push(LfsSeen {
                repo: repo.to_path_buf(),
                at: None,
                answer: false,
                looking: false,
                began: None,
                given_up: 0,
            });
            list.len() - 1
        }
    };
    let seen = &mut list[at];
    let stale = seen
        .at
        .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(60));
    // A look that has run for minutes is hung: it is given up on, so a new
    // one can start (the old one may still end and store its answer).
    let hung = seen
        .began
        .is_some_and(|t| t.elapsed() >= std::time::Duration::from_secs(120));
    // Each give-up leaves a stuck git behind, so only a few are allowed.
    if seen.looking && hung && seen.given_up >= LFS_RETRIES {
        return false;
    }
    if (seen.looking && !hung) || !stale {
        return false;
    }
    if seen.looking {
        seen.given_up += 1;
        if seen.given_up >= LFS_RETRIES {
            eprintln!(
                "Git LFS check of {} hung {} times; it is not looked at again this run.",
                repo.display(),
                seen.given_up
            );
        }
    }
    seen.looking = true;
    seen.began = Some(std::time::Instant::now());
    true
}

/// Looks at the repo (slow when git is) and keeps the answer. Run it on a
/// thread of its own, after `lfs_claim` said yes.
pub fn lfs_scan(repo: &std::path::Path) -> bool {
    // If the look panics, the guard still ends it: the flag is cleared and
    // "no" is kept for a minute, so waiting workers go on.
    struct Ends<'a>(&'a std::path::Path, Option<bool>);
    impl Drop for Ends<'_> {
        fn drop(&mut self) {
            let mut list = LFS_SEEN.lock().unwrap_or_else(|e| e.into_inner());
            list.retain(|s| s.repo != self.0);
            list.push(LfsSeen {
                repo: self.0.to_path_buf(),
                at: Some(std::time::Instant::now()),
                answer: self.1.unwrap_or(false),
                looking: false,
                began: None,
                given_up: 0,
            });
        }
    }
    let mut ends = Ends(repo, None);
    let answer = lfs_look(repo);
    ends.1 = Some(answer);
    answer
}

fn lfs_look(repo: &std::path::Path) -> bool {
    #[cfg(test)]
    let slow = LFS_SLOW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(path, _)| path == repo)
        .map(|(_, ms)| *ms);
    #[cfg(test)]
    let gate = LFS_GATE
        .lock()
        .unwrap()
        .iter()
        .find(|stub| stub.repo == repo)
        .map(|stub| (stub.window, stub.release.clone()));
    #[cfg(test)]
    if let Some((window, release)) = gate {
        if release.get().is_none() {
            assert_ne!(std::thread::current().id(), window, "git ran inline");
            release.wait();
        }
    }
    #[cfg(test)]
    if let Some(ms) = slow {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    says_lfs(&repo.join(".gitattributes")) || {
        let listed = crate::safe_git::command(repo)
            .args(["ls-files", "-z", "--", "*.gitattributes"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| out.stdout)
            .unwrap_or_default();
        listed
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
            .any(|name| says_lfs(&repo.join(String::from_utf8_lossy(name).as_ref())))
    }
}

/// Tells a team lead how many workers it may run at the same time.
fn worker_limit(project: &Project, repo: usize) -> String {
    match project.repos.get(repo).map_or(0, |r| r.max_workers) {
        0 => "
## How many workers
There is no fixed number. Decide yourself how many workers the work needs; do not start more than are useful.
".to_owned(),
        1 => "
## How many workers
The user allows 1 worker at a time in this repo. Plan the tasks one after another; a task you start while another runs will wait.
".to_owned(),
        n => format!("
## How many workers
The user allows at most {n} workers at the same time in this repo. Tasks you start beyond that wait until a worker is free.
"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo() -> Project {
        crate::demo::state().projects.remove(0)
    }

    /// One agent of each role.
    fn each_role(project: &Project) -> [&Agent; 3] {
        let find =
            |is: fn(&Role) -> bool| project.agents.iter().find(|a| is(&a.role)).expect("role");
        [
            find(|r| matches!(r, Role::Chief)),
            find(|r| matches!(r, Role::Lead { .. })),
            find(|r| matches!(r, Role::Worker { .. })),
        ]
    }

    /// About how many tokens a text costs: one per 4 characters, the usual
    /// rule of thumb for English and JSON (no tokenizer is available offline).
    fn tokens(text: &str) -> usize {
        text.chars().count().div_ceil(4)
    }

    /// What one turn's instructions and tool list cost, in tokens: the
    /// instructions, and the tools as `tools/list` sends them (none without).
    fn cost(project: &Project, agent: &Agent, tools: bool) -> (usize, usize) {
        let list = if tools {
            tokens(&serde_json::to_string(&crate::mcp::listed(&agent.role)).unwrap())
        } else {
            0
        };
        (tokens(&instructions(project, agent, tools)), list)
    }

    /// Every token here is paid on every turn of every agent. A change that
    /// makes a role's instructions plus tool list grow past its budget fails
    /// here: cut something, or raise the budget on purpose. Measured on the
    /// demo project (Ask me); see `tokens` for how.
    #[test]
    fn each_role_stays_within_its_token_budget() {
        // Orchestrator, team lead, worker: with tools, then with the block.
        // Before #131: 4675, 4227, 3192 with tools; 2032, 1906, 1526 with the block.
        // Lead budgets include GitHub sub-issues and labels (#488).
        // The orchestrator's include `note_decision` and `set_goal` (#498).
        const WITH_TOOLS: [usize; 3] = [3600, 3600, 2175];
        const WITH_BLOCK: [usize; 3] = [2125, 2150, 1600];
        let project = demo();
        for (i, agent) in each_role(&project).into_iter().enumerate() {
            let (text, list) = cost(&project, agent, true);
            let (block, _) = cost(&project, agent, false);
            eprintln!(
                "TOKENS {:?}: tools {text} + list {list} = {}; block {block}",
                agent.role,
                text + list
            );
            assert!(
                text + list <= WITH_TOOLS[i],
                "{:?}: {}",
                agent.role,
                text + list
            );
            assert!(block <= WITH_BLOCK[i], "{:?}: {block}", agent.role);
        }
    }

    /// With tools, an action's JSON is never shown for what a tool does (its
    /// listing already says what it takes), and never for `tell`, `done` or
    /// `ask_user`, which the block refuses then. Without tools, no tool is
    /// named.
    #[test]
    fn each_version_teaches_one_way_to_act() {
        let mut project = demo();
        for mode in [Mode::AskMe, Mode::Autopilot] {
            project.mode = mode;
            for agent in each_role(&project) {
                let tools = instructions(&project, agent, true);
                let block = instructions(&project, agent, false);
                assert!(tools.contains(TOOLS));
                assert!(!block.contains(TOOLS));
                for part in tools.split("{\"do\":\"").skip(1) {
                    let verb = part.split('"').next().unwrap();
                    assert!(["report", "suggest"].contains(&verb), "{verb}");
                }
                for name in ["send", "report_done", "check_mail", "mcp__sugento"] {
                    assert!(!block.contains(&format!("`{name}")), "{name}");
                }
                assert!(block.contains("{\"do\":\"tell\""));
            }
        }
    }

    #[test]
    fn every_permitted_action_has_instructions() {
        use crate::roles::{Verb, may};

        let project = demo();
        for agent in each_role(&project) {
            let role = &agent.role;
            let block = instructions(&project, agent, false);
            let tools = instructions(&project, agent, true);
            let list = crate::mcp::listed(role);
            for tool in crate::mcp::Tool::ALL {
                let Some(verb) = tool.replaces() else {
                    continue;
                };
                let action = match verb {
                    Verb::Tell => "tell",
                    Verb::Done => "done",
                    Verb::AskUser => "ask_user",
                    Verb::StatusReport => "status_report",
                    _ => tool.name(),
                };
                let allowed = may(role, verb).is_ok();
                let shown = list.iter().any(|entry| entry["name"] == tool.name());
                assert_eq!(shown, allowed, "{role:?} {tool:?}");
                let documented = block.contains(&format!("\"do\":\"{action}\""))
                    || block.contains(&format!("{action} ("));
                assert_eq!(documented, allowed, "{role:?} {action}");
            }
            assert!(block.contains("\"do\":\"suggest\""));
            assert!(tools.contains("\"do\":\"suggest\""));
            assert_eq!(
                block.contains("\"do\":\"report\""),
                may(role, Verb::Report).is_ok()
            );
            assert_eq!(
                tools.contains("\"do\":\"report\""),
                matches!(role, Role::Lead { .. })
            );
            if matches!(role, Role::Worker { .. }) {
                assert!(tools.contains("`report_done` with outcome `failed`"));
                assert!(block.contains("\"failed:\""));
            }
        }
    }

    #[test]
    fn autopilot_changes_every_role_and_ask_me_stays_as_it_was() {
        let ask = demo();
        assert_eq!(ask.mode, Mode::AskMe);
        let mut auto = demo();
        auto.mode = Mode::Autopilot;
        for (asking, deciding) in each_role(&ask).into_iter().zip(each_role(&auto)) {
            for tools in [false, true] {
                let before = instructions(&ask, asking, tools);
                let after = instructions(&auto, deciding, tools);
                let added = autopilot(&deciding.role);
                assert!(!before.contains("Autopilot"));
                assert!(added.contains("Do not ask for approval"));
                assert!(added.contains("cannot be undone"));
                assert!(added.contains("failed twice"));
                // The only difference is the added section.
                assert_ne!(before, after);
                assert_eq!(after.replace(&added, ""), before);
            }
        }
    }

    #[test]
    fn every_role_hands_back_instead_of_waiting_in_both_modes() {
        let mut project = demo();
        for (mode, tools) in [Mode::AskMe, Mode::Autopilot]
            .into_iter()
            .flat_map(|mode| [(mode, false), (mode, true)])
        {
            project.mode = mode;
            let [chief, lead, worker] =
                each_role(&project).map(|a| instructions(&project, a, tools));
            for text in [&chief, &lead, &worker] {
                assert!(text.contains("end your turn. The app wakes you"));
                assert!(text.contains("Never sleep, poll or run a watch loop"));
                // Waiting is only ever mentioned to forbid it.
                for line in text.lines().map(str::to_lowercase) {
                    let loops = ["sleep", "poll", "watch", "keep checking", "wait for the"];
                    assert!(
                        line.starts_with("never ") || !loops.iter().any(|w| line.contains(w)),
                        "{line}"
                    );
                }
            }
            for text in [&chief, &lead] {
                assert!(text.contains("Start independent pieces of work together"));
                assert!(text.contains("Then end your turn."));
                assert!(text.contains("Each task text is self-contained"));
                assert!(text.contains("evidence that proves it is done"));
                assert!(text.contains("only after the cause changed"));
            }
            assert!(lead.contains("no worker or queued task already exists"));
            if tools {
                assert!(lead.contains("`sub_issue`"));
                assert!(lead.contains("`set_labels`"));
            } else {
                assert!(lead.contains("{\"do\":\"sub_issue\",\"parent\":12,\"issue\":13}"));
                assert!(lead.contains("\"do\":\"set_labels\""));
            }
            assert!(lead.contains("one milestone per release"));
            assert!(worker.contains("Report done exactly once"));
            assert!(worker.contains(
                "Before every push, run the repo's format check (`cargo fmt --check` for Rust) and fix what it reports."
            ));
            assert!(worker.contains(
                "Never force push, on any branch. Merge main in; do not rebase pushed work."
            ));
            assert!(worker.contains(
                "No simulated OS input at all on this machine (no mouse, wheel, keyboard, SendInput, PostMessage)."
            ));
            assert!(worker.contains("what you did, what you found, what is left"));
            assert!(worker.contains("the PR number. Then end your turn."));
            let Role::Worker { card, .. } = each_role(&project)[2].role else {
                panic!("not a worker");
            };
            assert!(worker.contains(&format!("your task id ({card})")));
        }
    }

    #[test]
    fn only_a_repo_that_uses_lfs_gets_the_pull_line() {
        let dir = std::env::temp_dir().join(format!("sugento-lfs-prompt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut project = demo();
        let worker = project
            .agents
            .iter()
            .find(|a| matches!(a.role, Role::Worker { .. }))
            .cloned()
            .unwrap();
        let Role::Worker { repo, .. } = worker.role else {
            panic!("not a worker");
        };
        project.repos[repo].path = dir.clone();
        assert!(!build(&project, &worker, "", false).contains("git lfs pull"));
        std::fs::write(dir.join(".gitattributes"), "*.psd text\n").unwrap();
        assert!(!build(&project, &worker, "", false).contains("git lfs pull"));
        std::fs::write(
            dir.join(".gitattributes"),
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
        )
        .unwrap();
        assert!(build(&project, &worker, "", false).contains("run `git lfs pull`"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hung_look_is_given_up_on_so_a_new_one_can_start() {
        let dir = std::path::PathBuf::from("hung-look-repo-that-does-not-exist");
        assert!(lfs_claim(&dir));
        assert!(!lfs_claim(&dir), "one look at a time");
        {
            let mut list = LFS_SEEN.lock().unwrap();
            let seen = list.iter_mut().find(|s| s.repo == dir).unwrap();
            seen.began = Some(std::time::Instant::now() - std::time::Duration::from_secs(121));
        }
        assert!(lfs_claim(&dir), "a hung look must not block forever");
        // Only LFS_RETRIES give-ups: a stuck repo does not add a stuck git for ever.
        for _ in 1..LFS_RETRIES {
            let mut list = LFS_SEEN.lock().unwrap();
            let seen = list.iter_mut().find(|s| s.repo == dir).unwrap();
            seen.began = Some(std::time::Instant::now() - std::time::Duration::from_secs(121));
            drop(list);
            assert!(lfs_claim(&dir));
        }
        {
            let mut list = LFS_SEEN.lock().unwrap();
            let seen = list.iter_mut().find(|s| s.repo == dir).unwrap();
            seen.began = Some(std::time::Instant::now() - std::time::Duration::from_secs(121));
        }
        assert!(!lfs_claim(&dir), "the retries are used up");
        LFS_SEEN.lock().unwrap().retain(|s| s.repo != dir);
    }

    #[test]
    fn a_late_lfs_answer_puts_the_pull_line_into_later_prompts() {
        let dir = std::env::temp_dir().join(format!("sugento-lfs-late-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".gitattributes"), "*.bin filter=lfs\n").unwrap();
        let mut project = demo();
        let worker = project
            .agents
            .iter()
            .find(|a| matches!(a.role, Role::Worker { .. }))
            .cloned()
            .unwrap();
        let Role::Worker { repo, .. } = worker.role else {
            panic!("not a worker");
        };
        project.repos[repo].path = dir.clone();
        LFS_SLOW.lock().unwrap().push((dir.clone(), 5));
        LFS_LIMIT_TEST.lock().unwrap().push((dir.clone(), 1));
        // The check has not ended and the limit is over: the first prompt has no LFS line at all.
        assert!(lfs_claim(&dir));
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(lfs_ready(&dir));
        assert!(!build(&project, &worker, "", false).contains("Git LFS"));
        // The check ends later: the next prompt has it.
        assert!(lfs_scan(&dir));
        assert!(build(&project, &worker, "", false).contains("run `git lfs pull`"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gitattributes_in_a_folder_counts() {
        let dir = std::env::temp_dir().join(format!("sugento-lfs-nested-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        let git = |args: &[&str]| {
            let done = crate::safe_git::command(&dir).args(args).output().unwrap();
            assert!(done.status.success(), "{args:?}: {done:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(
            dir.join("assets").join(".gitattributes"),
            "*.bin filter=lfs\n",
        )
        .unwrap();
        git(&["add", "-A"]);
        assert!(uses_lfs(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn switching_tells_the_agents_that_already_started() {
        let mut project = demo();
        for agent in &mut project.agents {
            agent.primed = false;
            agent.busy = false;
            agent.notes.clear();
        }
        project.agents[0].primed = true;
        set_mode(&mut project, Mode::Autopilot);
        set_mode(&mut project, Mode::Autopilot);
        assert_eq!(project.agents[0].notes.len(), 1);
        assert!(project.agents[0].notes[0].contains("## Autopilot"));
        assert!(project.agents[1].notes.is_empty());
        set_mode(&mut project, Mode::AskMe);
        assert!(project.agents[0].notes[1].contains("back to Ask me"));
    }

    #[test]
    fn saved_data_without_a_mode_loads_as_ask_me() {
        let mut saved = serde_json::to_value(demo()).unwrap();
        assert!(saved.as_object_mut().unwrap().remove("mode").is_some());
        let project: Project = serde_json::from_value(saved).unwrap();
        assert_eq!(project.mode, Mode::AskMe);
    }
}
