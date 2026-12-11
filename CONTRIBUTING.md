# Contributing to Sugento

Thanks for helping. Small, focused pull requests are the easiest to review.

## Set up

1. Install [Rust](https://rustup.rs) (1.88 or newer), Git and the [GitHub CLI](https://cli.github.com).
2. Clone the repo and run `cargo run`.
3. Run `cargo run -- --demo` to see the app with sample data, without starting any agent.

## Before you open a pull request

Run these three commands. CI runs the first two on every pull request. The release build is checked by the release and installer workflows.

- `cargo fmt --check` checks the code formatting
- `cargo test` runs the tests
- `cargo build --release` builds the app the way the downloads are built

## Where things are

| File | What it holds |
| --- | --- |
| `src/main.rs` | App state and what happens on each event |
| `src/model.rs` | Projects, repos, agents, cards |
| `src/runner.rs` | Runs one agent turn with Claude Code, Codex CLI or Gemini CLI and reads its output |
| `src/actions.rs` | Reads the `sugento` action block from an agent's reply |
| `src/prompts.rs` | The role instructions of the orchestrator, leads and workers |
| `src/github.rs` | Calls to `git` and `gh` |
| `src/queue.rs` | The task queue: which planned task may start next |
| `src/ui.rs`, `src/map.rs`, `src/style.rs` | Everything on screen |
| `src/icons.rs` | Small line icons, drawn as SVG |
| `src/demo.rs` | Sample data for `--demo`; starts no agent and saves nothing |
| `src/paste.rs` | Pasting an image into the chat box |
| `src/setup.rs` | First-run checks: are the tools installed and signed in, is a folder a GitHub repo |
| `src/store.rs` | Saves and loads the app's data as one JSON file |
| `src/update.rs` | Finds newer releases and installs them |
| `src/usage.rs` | How much of each subscription is used up |

The website is no longer in this repo. It lives in [iiDon/sugento-landing](https://github.com/iiDon/sugento-landing).

## How pull requests are reviewed

1. Keep the pull request small and focused. It should close one issue.
2. Put evidence in the pull request: the test output, and a screenshot from `cargo run -- --demo` for anything you can see on screen. CI fails while an image is under `evidence/`: commit it, link it in the pull request by that commit's SHA, then delete it in the next commit.
3. Someone other than the author reviews it.
4. Fix the findings and resolve each review thread.
5. The reviewer squash-merges it. The author does not merge their own pull request.
6. CI must be green on Windows, Mac and Linux before merging.

## Adding a new agent tool

Add a variant to `Provider` in `src/model.rs`, then in `src/runner.rs` add how to build its command and how to read its JSON output. Nothing else needs to change.

## Reporting a bug

Open an issue with what you did, what you expected, what happened, your operating system, and the version of the agent tool (`claude --version` or `codex --version`).
