# Contributing to Sugento

Thanks for helping. Small, focused pull requests are the easiest to review.

## Set up

1. Install [Rust](https://rustup.rs) (1.88 or newer), Git and the [GitHub CLI](https://cli.github.com).
2. Clone the repo and run `cargo run`.
3. Run `cargo run -- --demo` to see the app with sample data, without starting any agent.

## Before you open a pull request

- `cargo fmt`
- `cargo clippy --all-targets`
- `cargo test`

## Where things are

| File | What it holds |
| --- | --- |
| `src/main.rs` | App state and what happens on each event |
| `src/model.rs` | Projects, repos, agents, cards |
| `src/runner.rs` | Launches Claude Code or Codex for one agent turn and reads its output |
| `src/actions.rs` | Reads the `sugento` action block from an agent's reply |
| `src/prompts.rs` | The role instructions of the orchestrator, leads and workers |
| `src/github.rs` | Calls to `git` and `gh` |
| `src/ui.rs`, `src/map.rs`, `src/style.rs` | Everything on screen |
| `docs/` | The website |

## Adding a new agent tool

Add a variant to `Provider` in `src/model.rs`, then in `src/runner.rs` add how to build its command and how to read its JSON output. Nothing else needs to change.

## Reporting a bug

Open an issue with what you did, what you expected, what happened, your operating system, and the version of the agent tool (`claude --version` or `codex --version`).
