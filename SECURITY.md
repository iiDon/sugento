# Security

Sugento starts coding agents that can edit files and run commands in your repos. Please treat problems here seriously.

## Reporting a problem

Do not open a public issue. Use GitHub's private report form: **Security → Report a vulnerability** on this repo. You will get an answer within a week.

## What to know

- Sugento uses the official tools you are signed in to. It creates separate local MCP tokens for agent turns and optional outside access. The outside token is stored in an owner-only file. Protect your account, clipboard, client configuration and crash dumps as secrets.
- Only give outside access to tools you trust with all projects. They can send work to agents under your project's permissions. Message labels help agents distinguish outside requests from human approvals. They cannot prevent every form of prompt injection.
- With **Full access** off, agents may read and edit files and run `git` and `gh` only.
- With **Full access** on, agents may run any command without asking. Turn it on only for repos you trust.
- The Merge button is the only way Sugento merges a pull request. Agents are not told to merge.
- The app's own `git` calls are hardened against a repo's config and hooks (see `src/safe_git/mod.rs`). Not covered: programs an agent starts itself, `.envrc`, and Claude plugins you enabled yourself.
- When a worktree's remote is a local path, the app's network calls to it are refused (they could start a program the repo names). The answer is "unknown", so keep always keeps that worktree.
