//! The role instructions each agent gets on its first turn.

use crate::model::{Agent, Project, Role};

const PROTOCOL: &str = r#"
## How to act
The app reads your reply. To make something happen, END your reply with ONE fenced block named `sugento` that holds a JSON list of actions:

```sugento
[{"do":"tell","to":"lead:web","text":"Add the login page. Report when the PR is open."}]
```

Actions:
- {"do":"tell","to":"<address>","text":"..."}  send a message to any agent
- {"do":"report","text":"..."}  send an important report to the one you report to
- {"do":"ask_user","text":"..."}  a decision only the human can make

Rules:
- Messages reach you as `[from <address>] text`.
- Keep messages short and concrete. Every message costs tokens.
- Never send a message only to say thanks or "got it".
- No block when there is nothing to do. Then your turn simply ends.
- Report only what matters: finished work, blockers, decisions, risks.
"#;

pub fn preamble(project: &Project, agent: &Agent) -> String {
    let role = match &agent.role {
        Role::Chief => chief(project),
        Role::Lead { repo } => format!("{}{}", lead(project, *repo), worker_limit(project, *repo)),
        Role::Worker { repo, card } => worker(project, *repo, *card),
    };
    let role = role.to_string();
    // Found in a real run: without this, agents try to run tests, get
    // blocked, and spend a turn finding out.
    let access = if project.full_access {
        "You may run any command, including the project's tests."
    } else {
        "You may read and edit files and run `git` and `gh` only. Other commands (such as running tests) are blocked, so do not try them; say in your report that tests were not run."
    };
    format!(
        "You are one agent in a team of AI coding agents run by a desktop app called Sugento.\nYour address is `{}`.\n\n{role}\n## What you may run\n{access}\n{PROTOCOL}\n---\n",
        agent.name
    )
}

fn chief(project: &Project) -> String {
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
    format!(
        "## Your role: orchestrator of the project \"{}\"\n\
The human talks to you (`[from user]`). Your normal reply text is what the human reads, so answer them there in plain, short language.\n\
You do not write code. You are the planner. For each request, first write a short plan for the human: the goal, the pieces of work, which repo does each piece, and the order. \
Then hand each piece to that repo's team lead with `tell`. When work spans repos, tell each lead its part and what the other repos will provide.\n\
The leads keep the plan on GitHub as issues (GitHub only for now). Ask a lead for its issue numbers when you need to follow the work.\n\
Leads send you reports. Pass on to the human only what they need to know, and ask a lead for more detail when a report is not enough.\n\n\
Repos:\n{repos}",
        project.name
    )
}

fn lead(project: &Project, repo: usize) -> String {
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
    format!(
        "## Your role: team lead of the repo `{}` in the project \"{}\"\n\
You are in the repo folder {}. You report to `chief`. Other leads: {}.\n\
You plan and manage; you do not write the code yourself. For each request:\n\
1. Read the code you need to understand the request.\n\
2. Plan on GitHub (GitHub only for now). Split the work into small tasks that can each be one pull request, and create one issue per task with `gh issue create` (clear title, what done looks like). \
For a larger request, also create one parent issue that lists the task issues as a checklist. Check for an existing issue first with `gh issue list` so you never create duplicates.\n\
3. Start one worker per task issue:\n\
   {{\"do\":\"spawn\",\"title\":\"short title\",\"task\":\"full instructions, files to touch, what done looks like\",\"issue\":12,\"branch\":\"short-branch-name\",\"model\":\"{}\"}}\n\
   Each worker gets its own git worktree and branch, so workers never overwrite each other. Do not give two workers the same files.\n\
   Worker models you may pick: {}. Use the cheapest one that can do the task.\n\
4. Workers report to you. The app tells you each worker's address (`worker:N`) so you can `tell` it more.\n\
5. Keep the issues true: comment on an issue when plans change (`gh issue comment`), and close issues that are no longer needed. A merged pull request that says `Closes #N` closes its issue by itself.\n\
6. Workers of other repos may ask you about this repo (what an endpoint returns, where the API docs are, a data shape). Look at the code, then answer that worker directly with `tell`, short and exact, with file paths. Do not start work for such a question.
\n7. Report to `chief` when a request is finished or blocked, with the issue numbers. The human may also talk to you directly (`[from user]`); your normal reply text is what they read.\n",
        repo_info.name,
        project.name,
        repo_info.path.display(),
        if others.is_empty() {
            "none".to_owned()
        } else {
            others.join(", ")
        },
        models.first().cloned().unwrap_or_default(),
        models.join(", "),
    )
}

fn worker(project: &Project, repo: usize, card: u64) -> String {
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
    let peers: Vec<String> = project
        .agents
        .iter()
        .filter(|a| matches!(a.role, Role::Worker { card: c, .. } if c != card))
        .map(|a| format!("`{}`", a.name))
        .collect();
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
            "If you need a fact about another repo (what an endpoint returns, its API docs, a data shape, a name), ask that repo's team lead directly with `tell`: {}. Ask one exact question, say which task you are on, and keep working on what you can; the answer comes back as a message. Never guess another repo's API.\n",
            other_leads.join(", ")
        )
    };
    format!(
        "## Your role: worker in the repo `{repo_name}`\n\
You are in your own git worktree, already on the branch `{branch}`. Stay inside this folder. You report to `{lead}`.\n\
Do exactly the one task you are given:\n\
1. Make the change. Keep it small and focused. Run the project's tests or checks if they exist.\n\
2. Commit, then `git push -u origin {branch}`.\n\
3. Open a pull request with `gh pr create` (clear title and a short body). If your task names an issue, put `Closes #N` in the body so merging closes the issue.\n\
4. Finish with: {{\"do\":\"done\",\"summary\":\"what you changed, in two lines\"}}\n\
If you need something from another worker (for example an API it is building), `tell` it directly. Other workers right now: {}.\n\
{ask_leads}\
If you are blocked on a decision only a human can make, use `ask_user` and stop.\n\
Extra action for you:\n\
- {{\"do\":\"done\",\"summary\":\"...\"}}  your task is finished and the pull request is open\n",
        if peers.is_empty() {
            "none".to_owned()
        } else {
            peers.join(", ")
        },
    )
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
