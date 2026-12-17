<div align="center">

<img src="assets/logo/sugento-app-icon.svg" width="96" alt="Sugento logo">

# Sugento

**One chat. A whole team of coding agents.**

Talk to one orchestrator per project. It writes the plan, keeps it on GitHub as issues, and runs a team lead for every repo with workers that open the pull requests. All on the AI subscriptions you already pay for.

[![Release](https://img.shields.io/github/v/release/iiDon/sugento?color=8B7CF6)](https://github.com/iiDon/sugento/releases)
[![CI](https://github.com/iiDon/sugento/actions/workflows/ci.yml/badge.svg)](https://github.com/iiDon/sugento/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-8B7CF6)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/built%20with-Rust%20%2B%20iced-8B7CF6)](https://iced.rs)

[Download](https://sugento.dev/#download) · [Website](https://sugento.dev/) · [How it works](#how-it-works) · [Contributing](CONTRIBUTING.md)

<img src="https://sugento.dev/hero.gif" alt="Sugento at work: the orchestrator, three repo leads and cards moving across their boards" width="100%">

</div>

## Why Sugento

Coding agents are good at one task in one repo. Real products are many tasks across several repos, and someone has to plan, split, hand out, check and report. Today that someone is you, with ten terminal tabs open.

Sugento gives that job to agents too:

- **You talk to one agent.** The orchestrator understands the whole project, writes the plan, and decides which repo does what.
- **The plan lives on GitHub.** Every repo has a team lead that turns its part of the plan into GitHub issues, one per task, and keeps them up to date.
- **Workers do the tasks.** Each one gets its own branch and git worktree, opens a pull request, and reports back.
- **Reports flow up, only when they matter.** Workers report to their lead, leads report to the orchestrator, and the orchestrator tells you what you need to know.

## Features

- **Live map.** See the orchestrator, every lead, and messages travelling between them.
- **Planning and issue management.** The orchestrator plans; leads create, link and close GitHub issues, and every pull request closes its issue.
- **A board per repo.** Cards move by themselves through *Building*, *Checking*, *Your call* and *Ready to ship*. Show one repo as a big board, or up to three side by side.
- **A board that feels alive.** When a lead starts a worker, a spark runs from the orchestrator through the lead, flies into the board and opens up into the new card right where it lands. A card that changes column flies over and opens in its new place; a card that leaves shrinks away. When a pull request is merged, its card celebrates with a check mark and confetti. Columns keep their height; the cards scroll inside. Dots on the map are real messages: blue for an order going down, green for a report coming up.
- **Streaming chat.** Answers appear word by word, with the steps the agent takes (files it reads, commands it runs) listed as it goes.
- **Card details.** Click any card for its repo, branch, issue, pull request, checks, worker and the task text. Every row is a link: it opens the right GitHub page, copies the branch, or starts a chat with the worker. Esc closes it.
- **Your own columns.** Rename, reorder and hide board columns in Settings, and switch on a *Shipped* column that keeps the last merged cards.
- **Plan and issues page.** See the orchestrator's plan and every GitHub issue per repo without opening GitHub.
- **Manage popup.** Click the orchestrator or a team lead to set models and worker limits, and read what the agents told each other.
- **A real chat.** Agent tabs, a multi-line message box, foldable steps and copy buttons.
- **Cancel a task.** The worker stops, the team lead checks it is safe, and the orchestrator tells you the result.
- **Workers ask across repos.** A web worker can ask the API repo's team lead what an endpoint returns, instead of guessing.
- **Updates on one click.** The app tells you when a new version is out and installs it for you.
- **Plan usage.** The sidebar shows how full your Claude and Codex limits are and when they reset (can be turned off).
- **Plain board.** One click swaps the map for a simple board: one column per lane across the whole window, with the cards of every repo.
- **Answer on the card.** When an agent needs your OK, its question shows on the card with Allow, Deny and Reply buttons.
- **Settings in pages.** Project, Team, Board, Permissions and App, with models you pick by clicking.
- **A limit per team lead.** Give each repo its own number of workers (say 5 for web, 2 for api), or leave it open and let the lead decide.
- **Make it yours.** Drag the borders of the side panels to resize them, hide either side panel, hold the middle mouse button to drag the board around, zoom the board with Ctrl + mouse wheel and the whole app with Ctrl + plus or minus. Each card shows the model doing the work.
- **Tidy by itself.** When a pull request is merged, its card leaves the board and the worker's folder is removed.
- **Boards you can trust.** Card state comes from GitHub (checks, reviews, conflicts), not from what an agent claims.
- **Self-healing pull requests.** When CI fails or a reviewer asks for changes, the worker is told and fixes it, up to three tries before it asks you.
- **Agents talk to each other.** A web worker can ask the API worker for the endpoint it needs.
- **Uses your subscriptions.** Sugento drives the official command-line tools you are already signed in to. It never sees a password or an API key.
- **Mix models and tools.** Your smartest model plans and manages, and it can hand the tasks to workers from a different tool. For example, Claude Fable as orchestrator with Codex and Gemini workers: `claude:fable` on top, `codex, gemini:flash, claude:haiku` below.
- **Chat with anyone.** The chat on the right is the orchestrator. Click a lead on the map, or a card, to talk to that agent instead.
- **Settings for everything.** Models, how many agents run at once, self-fix tries, permissions, zoom, and adding repos later.
- **Native and fast.** One small Rust binary. No browser engine, no account, no server.

### Supported agents

| Tool | Status |
| --- | --- |
| Claude Code | Supported |
| Codex CLI | Supported |
| Gemini CLI | Experimental: built from its documentation, not yet tried against the real tool |

## Install

Download the file for your system from [Releases](https://github.com/iiDon/sugento/releases/latest) (or from [sugento.dev](https://sugento.dev/#download)):

- **Windows:** `Sugento-Setup-x64.exe` (installer)
- **Mac:** `Sugento-macos-arm64.dmg` for Apple chips (M1 and newer), `Sugento-macos-x64.dmg` for Intel chips
- **Linux:** `Sugento-linux-x86_64.AppImage` (runs anywhere), or `sugento-linux-amd64.deb` for Debian and Ubuntu

The Mac and Linux builds are new and less tested than the Windows one.

**Updates:** Sugento updates itself on Windows, on Mac, and on Linux when you run the AppImage. If you installed the `.deb`, download the new `.deb` from Releases to update.

You also need:

- [Git](https://git-scm.com) and the [GitHub CLI](https://cli.github.com), signed in with `gh auth login`
- At least one agent tool, signed in: [Claude Code](https://claude.com/claude-code), [Codex CLI](https://github.com/openai/codex) or [Gemini CLI](https://github.com/google-gemini/gemini-cli)

## Quick start

Open Sugento and click **Set up my first project**. The setup takes four short steps:

1. **Tools.** Sugento checks that Git, the GitHub CLI and your agent tools are installed and signed in, and tells you the exact fix for anything missing.
2. **Repos.** Pick one or more repo folders. Each is checked right away: is it a git repo, and which GitHub repo is it?
3. **Team.** Pick the orchestrator model and the worker models with one click each. Only tools you really have can be picked.
4. **First task.** Say what you want, for example: *"Add gift cards: buy one on the web, redeem it in the mobile app."*

Then watch the boards. Answer cards in **Your call**, and press **Merge** on cards in **Ready to ship**.

<img src="https://sugento.dev/setup.png" alt="The guided setup checking the installed tools" width="100%">

Want to see it first? Click **Watch the demo** on the first screen. It shows a busy sample team; nothing runs and nothing is saved.

For scripts: `sugento --new-project <repo folder>` creates a project, `sugento --say "<text>"` sends a first message to the orchestrator, and the `SUGENTO_HOME` variable moves where Sugento keeps its data.

Experimental: with `SUGENTO_MCP=1`, Sugento runs its own MCP server on this computer and Claude Code and Codex agents get it as their only MCP server (not Gemini). A worker with full access also gets the servers of the repo's `.mcp.json`, after you approve the file in the sidebar; a changed file is asked about again. Project settings can limit workers to Sugento's server only. So far its tools are `whoami`, `send`, `report_done`, `check_mail`, `ask`, the card tools (`move_card`, `finish_card`, `reopen_card`), the team tools for team leads (`spawn`, `queue`, `request_review`, which asks the app to look at a card's pull request now; the app's own rules then decide, including Autopilot merge), the column tools (`set_columns`, `add_column`, `rename_column`, `move_column`, `remove_column`, `suggest_column`) and the step tools (`set_steps`, `update_step`), `add_repo` (orchestrator only), each only for the roles that may use that action; calls are logged in `mcp/calls.log` in Sugento's data folder.

**Outside access** is off by default in Settings → App. It lets trusted local MCP clients use `list_projects`, `list_cards`, `status`, `send_message` and `answer_question`. Clients can read all projects and direct agents that can edit files and run code. Messages identify the outside app. Questions marked `answer_in_sugento`, including repository creation and Allow/Deny prompts, require a response in Sugento.

Copy the loopback address and token from Settings. Configure your client's protected secret store to send `Authorization: Bearer <token>`. Keep the token out of shell history, command arguments and shared configuration. Clear clipboard history after copying. Regenerate the token if exposed. If the saved port is busy, Sugento changes both the address and token. Turning outside access off closes the port.

## How it works

```
                 You
                  │  one chat
            Orchestrator            best model, plans across repos
        ┌─────────┼─────────┐
     Lead: web  Lead: api  Lead: mobile    best model, plans one repo, creates issues
      │  │        │           │  │
   workers      workers     workers        cheaper models, one task = one branch = one PR
```

Each agent turn is one run of the official command-line tool (`claude -p`, `codex exec` or `gemini`) in the right folder. An agent acts by ending its reply with a small JSON block:

````
```sugento
[{"do":"spawn","title":"Redeem screen","task":"…","issue":12,"branch":"redeem-screen","model":"claude:haiku"},
 {"do":"report","text":"API endpoints are merged."}]
```
````

| Action | Who | What it does |
| --- | --- | --- |
| `tell` | everyone | Sends a message to any agent by address (`chief`, `lead:web`, `worker:7`) |
| `report` | leads, workers | Sends an important report one level up |
| `spawn` | leads | Starts a worker on a new branch and worktree for one issue, and adds a card |
| `ask_user` | everyone | Moves the card to *Your call* and waits for your answer |
| `done` | workers | Marks the task finished once the pull request is open |

Every 30 seconds Sugento asks GitHub for the state of each pull request and moves the cards to match.

### The four columns

| Column | A card is here when |
| --- | --- |
| Building | An agent is writing the code |
| Checking | The pull request is open; checks and review are running |
| Your call | It needs a decision from you: a question, a closed pull request, or a problem the worker could not fix by itself |
| Ready to ship | Everything is green; press Merge |

<img src="https://sugento.dev/card-details.png" alt="Card details popup" width="100%">

## Settings

The first run needs no setup. Everything else is in **Settings**, one click away:

| Setting | Default | Notes |
| --- | --- | --- |
| Orchestrator and lead model | `claude:fable` | Written as `tool:model`, for example `codex` or `claude:opus` |
| Worker models | `claude:haiku, claude:sonnet` | Leads pick one per task; the first is the default. Mix tools freely, such as `codex, gemini:flash` |
| Agents at the same time | 5 | Lower is gentler on your usage limits |
| Self-fix tries | 3 | How often a worker fixes its own pull request before the card becomes your call |
| Full access | Off | Off: agents may read and edit files and run `git` and `gh`. On: agents may run any command without asking, which they need to run your tests |
| Zoom | 100% | Fit more boards on screen |
| Repos | | Add a repo to a project at any time |

### Slow or broken start on Windows

To start faster, Sugento looks for a real GPU in Vulkan first and then sets up only Vulkan; without one, over Remote Desktop, or if the check fails, it sets up every graphics backend as before. If the window never opens or looks wrong after an update, set `SUGENTO_ALL_GPU_BACKENDS=1` (or `WGPU_BACKEND=vulkan,dx12,gl`, or any `WGPU_BACKEND` or `ICED_BACKEND` of your own) to get the old start back. A start that died before its window opened turns the Vulkan-only start off by itself: it leaves a `gpu-vulkan-unfinished` file in the data folder; delete that file to try again.

## Build from source

```
git clone https://github.com/iiDon/sugento
cd sugento
cargo run --release
```

Needs [Rust](https://rustup.rs) 1.88 or newer. Run the tests with `cargo test`.

## Roadmap

- Test Gemini CLI support against the real tool
- Other issue trackers besides GitHub
- Signed installers for Windows, macOS and Linux

## Contributing

Bug reports and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first. To report a security problem, see [SECURITY.md](SECURITY.md).

## A note on subscriptions

Sugento runs the official tools on your own machine with your own sign-in, the same as running them in a terminal. Check each provider's terms to be sure your plan allows this kind of automated use.

## License

[MIT](LICENSE)

Code in chat is coloured with [syntect](https://github.com/trishume/syntect) (MIT) and the syntax definitions it bundles, from Sublime Text's [Packages](https://github.com/sublimehq/Packages) (permissive: use, modify and distribute are granted; a few files carry their own licence).
