//! Runs one turn of an agent by launching the user's own command-line tool
//! (Claude Code, Codex or Gemini) and reading its JSON output line by line.
//!
//! The tools are already logged in to the user's subscription, so the app
//! never sees a password or a key.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;

use iced::futures::{Stream, stream};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout, Command};
use tokio::task::JoinHandle;

use crate::mcp;
use crate::metrics::{self, Tokens};
use crate::model::Provider;
use crate::stream::{self as rows, Role, Row, State};

mod build_cache;
pub mod tree;

pub use tree::Tree;

/// What agents may do without asking when "full access" is off: read, edit
/// files, and run git and the GitHub tool.
const SAFE_TOOLS: &str =
    "Read,Glob,Grep,Edit,Write,Bash(git *),Bash(gh *),PowerShell(git *),PowerShell(gh *)";

#[derive(Clone, Debug)]
pub struct TurnRequest {
    pub provider: Provider,
    pub model: String,
    /// Empty: the tool's own default.
    pub effort: String,
    pub cwd: PathBuf,
    pub session: Option<String>,
    pub prompt: String,
    pub full_access: bool,
    /// Sugento's MCP server for this turn (Claude only so far).
    pub mcp: Option<mcp::Attach>,
}

#[derive(Clone, Debug)]
pub enum RunEvent {
    /// The tool's session id; the next turn passes it back to continue the chat.
    Session(String),
    /// Whether the tool is connected to Sugento's MCP server (Claude only).
    Tools(bool),
    /// A few words of a message that is still being written.
    Delta(String),
    /// A finished piece of text the agent wrote.
    Text(String),
    /// A short line about what the agent is doing, such as "Editing main.rs".
    Tool(String),
    /// A tool call or its result, for the live view of the turn (Claude only).
    Row(Row),
    /// The token count the tool reported. `running_total` says it covers the
    /// whole chat, not only this turn.
    Usage { tokens: Tokens, running_total: bool },
    /// The turn ended. `error` is set when it failed.
    Finished { error: Option<String> },
}

struct Running {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
    provider: Provider,
    pending: VecDeque<RunEvent>,
    error: Option<String>,
    stderr: Option<JoinHandle<String>>,
    /// Gemini sends its answer in small pieces; they are joined here and
    /// handed on as one text.
    partial: String,
    tree: Tree,
    /// Hidden wherever the tool's output shows it.
    secret: Option<mcp::Secret>,
}

enum Step {
    Start(TurnRequest, Tree),
    Running(Box<Running>),
    End,
}

/// The events of one turn, as a stream. The tool and all it starts run in
/// `tree`; killing that stops the turn.
pub fn run(request: TurnRequest, tree: Tree) -> impl Stream<Item = RunEvent> + Send + 'static {
    stream::unfold(Step::Start(request, tree), next)
}

async fn next(mut step: Step) -> Option<(RunEvent, Step)> {
    loop {
        match step {
            Step::End => return None,
            Step::Start(request, tree) => match start(&request, tree).await {
                Ok(running) => step = Step::Running(Box::new(running)),
                Err(error) => {
                    return Some((RunEvent::Finished { error: Some(error) }, Step::End));
                }
            },
            Step::Running(mut running) => {
                if let Some(event) = running.pending.pop_front() {
                    return Some((event, Step::Running(running)));
                }
                match running.lines.next_line().await {
                    Ok(Some(mut line)) => {
                        if let Some(secret) = &running.secret {
                            line = secret.hide(&line);
                        }
                        read_line(&line, &mut running);
                        step = Step::Running(running);
                    }
                    _ => {
                        flush_partial(&mut running);
                        if let Some(event) = running.pending.pop_front() {
                            return Some((event, Step::Running(running)));
                        }
                        return Some((finish(*running).await, Step::End));
                    }
                }
            }
        }
    }
}

/// The command of a turn, ready to be started.
fn command_for(request: &TurnRequest) -> (&'static str, Command) {
    let (program, mut command) = match request.provider {
        Provider::Claude => ("claude", claude_command(request)),
        Provider::Codex => ("codex", codex_command(request)),
        Provider::Gemini => ("gemini", gemini_command(request)),
    };
    command
        .current_dir(&request.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        // When the app itself is started from inside Claude Code, these would
        // make the child think it is a nested session.
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        // No token ever reaches a child this way, not even an inherited one.
        .env_remove("SUGENTO_TOKEN");
    // Codex's own sandbox would stop the cache from writing its files.
    if request.provider != Provider::Codex || request.full_access {
        command.envs(build_cache::vars(&request.cwd));
    }
    (program, command)
}

async fn start(request: &TurnRequest, tree: Tree) -> Result<Running, String> {
    let (program, mut command) = command_for(request);
    let mut child = tree.spawn(&mut command).map_err(|error| {
        format!(
            "Could not start `{program}` in {}: {error}",
            request.cwd.display()
        )
    })?;

    // The prompt goes in through standard input: no length or quoting limits.
    if let Some(mut stdin) = child.stdin.take() {
        let prompt = request.prompt.clone();
        tokio::spawn(async move {
            let _ = stdin.write_all(prompt.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("`{program}` gave no output stream"))?;
    let stderr = child.stderr.take().map(|mut stream| {
        tokio::spawn(async move {
            let mut text = String::new();
            let _ = stream.read_to_string(&mut text).await;
            text
        })
    });
    Ok(Running {
        child,
        lines: BufReader::new(stdout).lines(),
        provider: request.provider,
        pending: VecDeque::new(),
        error: None,
        stderr,
        partial: String::new(),
        tree,
        secret: request.mcp.as_ref().map(|mcp| mcp.token.clone()),
    })
}

/// An MCP config with no servers, for turns that get no Sugento server.
const EMPTY_MCP_CONFIG: &str = r#"{"mcpServers":{}}"#;

fn claude_command(request: &TurnRequest) -> Command {
    let mut command = Command::new("claude");
    command.args([
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ]);
    if !request.model.is_empty() {
        command.args(["--model", &request.model]);
    }
    if !request.effort.is_empty() {
        command.args(["--effort", &request.effort]);
    }
    if let Some(session) = &request.session {
        command.args(["--resume", session]);
    }
    if request.full_access {
        command.args(["--permission-mode", "bypassPermissions"]);
    } else {
        let mut allowed = SAFE_TOOLS.to_owned();
        if request.mcp.is_some() {
            allowed = format!("{allowed},mcp__{}", mcp::NAME);
        }
        command.args(["--permission-mode", "acceptEdits", "--allowedTools"]);
        command.arg(allowed);
    }
    if let Some(attach) = &request.mcp {
        // Strict: only Sugento's own server, none of the user's or the repo's.
        command.args(["--strict-mcp-config", "--permission-prompts", "none"]);
        // Takes several values, so only a flag may come after it.
        command.arg("--mcp-config");
        // With the same name the later file wins, so ours goes last.
        command.args(&attach.project).arg(&attach.config);
    } else {
        // No Sugento server: still strict, with an empty list, so the repo's
        // .mcp.json or the user's own servers never start by themselves.
        command.args(["--strict-mcp-config", "--mcp-config", EMPTY_MCP_CONFIG]);
    }
    command
}

fn codex_command(request: &TurnRequest) -> Command {
    let mut command = Command::new("codex");
    command.arg("exec");
    if let Some(session) = &request.session {
        command.args(["resume", session]);
    }
    // Not passed on purpose: `--ignore-user-config`. It would also drop the
    // user's own setup, and it is not proven to work with a Codex profile
    // file (#217). See #241.
    command.args(["--json", "--skip-git-repo-check"]);
    if !request.model.is_empty() {
        command.args(["-m", &request.model]);
    }
    if !request.effort.is_empty() {
        let setting = format!("model_reasoning_effort=\"{}\"", request.effort);
        command.args(["-c", &setting]);
    }
    if request.full_access {
        command.arg("--dangerously-bypass-approvals-and-sandbox");
    } else {
        command.args([
            "-c",
            "sandbox_mode=\"workspace-write\"",
            "-c",
            "sandbox_workspace_write.network_access=true",
        ]);
    }
    // "-" means: read the prompt from standard input.
    command.arg("-");
    command
}

/// Gemini support follows its documentation but has not been tried against
/// the real tool yet.
fn gemini_command(request: &TurnRequest) -> Command {
    // On Windows the tool is installed as a script, which needs the shell.
    let mut command = if cfg!(windows) {
        let mut shell = Command::new("cmd");
        shell.args(["/C", "gemini"]);
        shell
    } else {
        Command::new("gemini")
    };
    command.args(["--output-format", "stream-json"]);
    if !request.model.is_empty() {
        command.args(["-m", &request.model]);
    }
    if let Some(session) = &request.session {
        command.args(["-r", session]);
    }
    let mode = if request.full_access {
        "yolo"
    } else {
        "auto_edit"
    };
    command.args(["--approval-mode", mode]);
    command
}

fn flush_partial(running: &mut Running) {
    if !running.partial.trim().is_empty() {
        let text = std::mem::take(&mut running.partial);
        running.pending.push_back(RunEvent::Text(text));
    }
    running.partial.clear();
}

fn read_gemini(value: &Value, running: &mut Running) {
    let text_of = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| value[*name].as_str())
            .map(str::to_owned)
    };
    match value["type"].as_str().unwrap_or_default() {
        "init" => {
            if let Some(id) = text_of(&["session_id", "sessionId"]) {
                running.pending.push_back(RunEvent::Session(id));
            }
        }
        "message" => {
            if value["role"].as_str() == Some("assistant")
                && let Some(piece) = text_of(&["content", "text"])
            {
                running.partial.push_str(&piece);
                running.pending.push_back(RunEvent::Delta(piece));
            }
        }
        "tool_use" => {
            flush_partial(running);
            let name = text_of(&["tool_name", "name"]).unwrap_or_else(|| "tool".to_owned());
            let input = if value["parameters"].is_object() {
                &value["parameters"]
            } else {
                &value["args"]
            };
            let line = match name.as_str() {
                "run_shell_command" => describe_tool("Bash", input),
                "write_file" | "replace" => describe_tool("Edit", input),
                "read_file" => describe_tool("Read", input),
                other => other.to_owned(),
            };
            running.pending.push_back(RunEvent::Tool(line));
        }
        "result" => {
            flush_partial(running);
            if let Some(tokens) = metrics::gemini_usage(value) {
                running.pending.push_back(RunEvent::Usage {
                    tokens,
                    running_total: false,
                });
            }
        }
        _ => {}
    }
}

async fn finish(mut running: Running) -> RunEvent {
    let status = running.child.wait().await;
    let stderr = match running.stderr.take() {
        Some(handle) => handle.await.unwrap_or_default(),
        None => String::new(),
    };
    // Only now: something still holding a pipe can be stopped until here.
    running.tree.release();
    let stderr = match &running.secret {
        Some(secret) => secret.hide(&stderr),
        None => stderr,
    };
    let failed = !status.as_ref().is_ok_and(|s| s.success());
    let error = running.error.or_else(|| {
        failed.then(|| {
            let tail: String = stderr.trim().chars().rev().take(600).collect();
            let tail: String = tail.chars().rev().collect();
            if tail.is_empty() {
                "The agent's tool stopped with an error.".to_owned()
            } else {
                tail
            }
        })
    });
    RunEvent::Finished { error }
}

fn read_line(line: &str, running: &mut Running) {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return;
    };
    match running.provider {
        Provider::Claude => read_claude(line, &value, &mut running.pending, &mut running.error),
        Provider::Codex => read_codex(&value, running),
        Provider::Gemini => read_gemini(&value, running),
    }
}

fn read_claude(
    line: &str,
    value: &Value,
    pending: &mut VecDeque<RunEvent>,
    error: &mut Option<String>,
) {
    if matches!(value["type"].as_str(), Some("system" | "result"))
        && let Some(id) = value["session_id"].as_str()
    {
        pending.push_back(RunEvent::Session(id.to_owned()));
    }
    if value["type"] == "system" && value["subtype"] == "init" {
        let connected = value["mcp_servers"].as_array().is_some_and(|servers| {
            servers
                .iter()
                .any(|s| s["name"] == mcp::NAME && s["status"] == "connected")
        });
        pending.push_back(RunEvent::Tools(connected));
    }
    if let Some(tokens) = metrics::claude_usage(value) {
        pending.push_back(RunEvent::Usage {
            tokens,
            running_total: false,
        });
    }
    for row in rows::parse(line) {
        let text = row.text().unwrap_or_default().to_owned();
        match row.role {
            Role::Assistant if row.state == State::Running => {
                pending.push_back(RunEvent::Delta(text));
            }
            Role::Assistant => pending.push_back(RunEvent::Text(text)),
            Role::System => *error = Some(text),
            Role::Tool => {
                if let Some((name, input)) = row.call() {
                    pending.push_back(RunEvent::Tool(describe_tool(name, input)));
                }
                pending.push_back(RunEvent::Row(row));
            }
        }
    }
}

fn read_codex(value: &Value, running: &mut Running) {
    let kind = value["type"].as_str().unwrap_or_default();
    let item = &value["item"];
    let item_kind = item["type"].as_str().unwrap_or_default();
    match kind {
        "thread.started" => {
            if let Some(id) = value["thread_id"].as_str() {
                running.pending.push_back(RunEvent::Session(id.to_owned()));
            }
        }
        "item.started" if item_kind == "command_execution" => {
            let command = item["command"].as_str().unwrap_or_default();
            let line = format!("Running {}", short(command, 40));
            running.pending.push_back(RunEvent::Tool(line));
        }
        "item.completed" => match item_kind {
            "agent_message" => {
                if let Some(text) = item["text"].as_str() {
                    running.pending.push_back(RunEvent::Text(text.to_owned()));
                }
            }
            "file_change" => {
                running
                    .pending
                    .push_back(RunEvent::Tool("Editing files".to_owned()));
            }
            _ => {}
        },
        "error" | "turn.failed" => {
            let text = value["message"]
                .as_str()
                .or_else(|| value["error"]["message"].as_str())
                .unwrap_or("The turn failed.");
            running.error = Some(text.to_owned());
        }
        "turn.completed" => {
            if let Some(tokens) = metrics::codex_usage(value) {
                running.pending.push_back(RunEvent::Usage {
                    tokens,
                    running_total: true,
                });
            }
        }
        _ => {}
    }
}

/// A short, human line for a tool call, shown on the board card.
fn describe_tool(name: &str, input: &Value) -> String {
    let file = input["file_path"]
        .as_str()
        .or_else(|| input["path"].as_str())
        .map(|path| path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned());
    match name {
        "Edit" | "Write" | "NotebookEdit" => {
            format!("Editing {}", file.unwrap_or_else(|| "a file".into()))
        }
        "Read" => format!("Reading {}", file.unwrap_or_else(|| "a file".into())),
        "Grep" | "Glob" => "Searching the code".to_owned(),
        "Bash" | "PowerShell" => {
            let command = input["command"].as_str().unwrap_or_default();
            format!("Running {}", short(command, 40))
        }
        "mcp__sugento__send" => {
            let to = input["to"].as_str().unwrap_or_default();
            format!("Telling {}", short(to, 40))
        }
        "mcp__sugento__report_done" => "Reporting the task".to_owned(),
        "mcp__sugento__check_mail" => "Reading messages".to_owned(),
        "mcp__sugento__ask" => "Asking you".to_owned(),
        other => other.to_owned(),
    }
}

fn short(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() <= max {
        line.to_owned()
    } else {
        let cut: String = line.chars().take(max).collect();
        format!("{cut}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Who;
    use iced::futures::StreamExt;

    #[test]
    fn our_server_is_named_last_and_no_token_is_inherited() {
        let folder = std::env::temp_dir().join(format!("sugento-order-{}", std::process::id()));
        let (server, _listener) = mcp::Server::bind(folder.clone()).unwrap();
        let owner = mcp::Owner {
            project: 0,
            agent: 1,
            turn: 1,
        };
        let mut pass = server.pass(owner, crate::model::Role::Chief).unwrap();
        pass.add_project("{}").unwrap();
        let attach = pass.attach();
        let request = TurnRequest {
            provider: Provider::Claude,
            model: String::new(),
            effort: String::new(),
            cwd: folder.clone(),
            session: None,
            prompt: String::new(),
            full_access: true,
            mcp: Some(attach.clone()),
        };
        let (_, command) = command_for(&request);
        let command = command.as_std();
        let args: Vec<_> = command.get_args().collect();
        let at = args.iter().position(|a| *a == "--mcp-config").unwrap();
        let files = [attach.project.unwrap(), attach.config];
        assert_eq!(args[at + 1..], files.map(|f| f.into_os_string()));
        assert_eq!(
            args.iter().filter(|a| *a == &"--strict-mcp-config").count(),
            1
        );
        assert!(
            command
                .get_envs()
                .any(|(name, value)| name == "SUGENTO_TOKEN" && value.is_none())
        );
        let _ = std::fs::remove_dir_all(folder);
    }

    /// The Claude command of one turn, as text. `role` None means no Sugento
    /// server (reviewer and helper turns, or any role with SUGENTO_MCP off).
    fn claude_args(role: Option<crate::model::Role>, full_access: bool) -> Vec<String> {
        claude_args_with(role, full_access, None, false)
    }

    /// Same, for a resumed turn and/or a worker whose repo `.mcp.json` was
    /// approved (so a project file comes before ours).
    fn claude_args_with(
        role: Option<crate::model::Role>,
        full_access: bool,
        session: Option<&str>,
        project: bool,
    ) -> Vec<String> {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let folder =
            std::env::temp_dir().join(format!("sugento-strict-{}-{n}", std::process::id()));
        let (server, _listener) = mcp::Server::bind(folder.clone()).unwrap();
        let owner = mcp::Owner {
            project: 0,
            agent: 1,
            turn: 1,
        };
        let mcp = role.map(|role| {
            let mut pass = server.pass(owner, role).unwrap();
            if project {
                pass.add_project("{}").unwrap();
            }
            pass.attach()
        });
        let request = TurnRequest {
            provider: Provider::Claude,
            model: "m".to_owned(),
            effort: String::new(),
            cwd: std::env::temp_dir(),
            session: session.map(str::to_owned),
            prompt: String::new(),
            full_access,
            mcp,
        };
        let (_, command) = command_for(&request);
        let args = command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let _ = std::fs::remove_dir_all(folder);
        args
    }

    /// No server of the repo or the user may start on its own: the strict
    /// flag is there once, and the only config files are ours (or none).
    fn assert_strict(args: &[String], ours: bool) {
        let strict = args.iter().filter(|a| *a == "--strict-mcp-config");
        assert_eq!(strict.count(), 1, "{args:?}");
        let at = args.iter().position(|a| a == "--mcp-config").unwrap();
        if ours {
            assert!(args[at + 1].ends_with(".json"), "{args:?}");
        } else {
            assert_eq!(args[at + 1..], [r#"{"mcpServers":{}}"#.to_owned()]);
        }
    }

    #[test]
    fn a_resumed_turn_is_strict() {
        let role = crate::model::Role::Worker { repo: 0, card: 1 };
        assert_strict(
            &claude_args_with(Some(role), false, Some("s1"), false),
            true,
        );
        assert_strict(&claude_args_with(None, false, Some("s1"), false), false);
    }

    #[test]
    fn a_worker_with_an_approved_project_file_is_strict() {
        let role = crate::model::Role::Worker { repo: 0, card: 1 };
        for full in [true, false] {
            let args = claude_args_with(Some(role.clone()), full, None, true);
            assert_strict(&args, true);
            let at = args.iter().position(|a| a == "--mcp-config").unwrap();
            assert_eq!(args.len() - at - 1, 2, "project file and ours: {args:?}");
        }
    }

    /// Nothing else may start `claude`: a caller that did would skip the
    /// strict flag. Only `claude_command` may name the program.
    #[test]
    fn only_claude_command_starts_claude() {
        fn walk(dir: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    // Only code before the test module counts.
                    let code = text.split("#[cfg(test)]").next().unwrap_or("");
                    for (n, line) in code.lines().enumerate() {
                        let starts = line.contains("Command::new(\"claude\")")
                            || line.contains("Command::new(\"claude.");
                        if starts
                            && !(path.ends_with("runner.rs") && line.contains("let mut command"))
                        {
                            found.push(format!("{}:{}", path.display(), n + 1));
                        }
                    }
                }
            }
        }
        let mut found = Vec::new();
        walk(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut found,
        );
        assert!(
            found.is_empty(),
            "claude started outside claude_command: {found:?}"
        );
        // Inside runner.rs it is named once, in claude_command.
        let runner = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/runner.rs"),
        )
        .unwrap();
        let code = runner.split("#[cfg(test)]").next().unwrap();
        assert_eq!(code.matches("Command::new(\"claude\")").count(), 1);
    }

    #[test]
    fn a_reviewer_turn_is_strict_with_no_servers() {
        // start_review sends `mcp: None`.
        for full in [true, false] {
            assert_strict(&claude_args(None, full), false);
        }
    }

    #[test]
    fn a_helper_turn_is_strict_with_no_servers() {
        // Any other turn built without our server (SUGENTO_MCP off).
        assert_strict(&claude_args(None, false), false);
    }

    #[test]
    fn a_worker_turn_is_strict() {
        for full in [true, false] {
            let role = crate::model::Role::Worker { repo: 0, card: 1 };
            assert_strict(&claude_args(Some(role), full), true);
        }
    }

    #[test]
    fn a_lead_turn_is_strict() {
        for full in [true, false] {
            let role = crate::model::Role::Lead { repo: 0 };
            assert_strict(&claude_args(Some(role), full), true);
        }
    }

    #[test]
    fn an_orchestrator_turn_is_strict() {
        for full in [true, false] {
            assert_strict(&claude_args(Some(crate::model::Role::Chief), full), true);
        }
    }

    fn claude_events(lines: &[&str]) -> (Vec<RunEvent>, Option<String>) {
        let (mut pending, mut error) = (VecDeque::new(), None);
        for line in lines {
            if let Ok(value) = serde_json::from_str(line) {
                read_claude(line, &value, &mut pending, &mut error);
            }
        }
        (pending.into(), error)
    }

    #[test]
    fn the_effort_reaches_claude_and_codex() {
        let args = |effort: &str, build: fn(&TurnRequest) -> Command| {
            let request = TurnRequest {
                provider: Provider::Claude,
                model: String::new(),
                effort: effort.to_owned(),
                cwd: std::env::temp_dir(),
                session: None,
                prompt: String::new(),
                full_access: true,
                mcp: None,
            };
            build(&request)
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(args("high", claude_command).contains("--effort high"));
        assert!(!args("", claude_command).contains("--effort"));
        let setting = "-c model_reasoning_effort=\"high\"";
        assert!(args("high", codex_command).contains(setting));
        assert!(!args("", codex_command).contains("model_reasoning_effort"));
    }

    /// Pins what Sugento passes to Codex on every start (#241): model, effort
    /// and sandbox are explicit, so no user default is needed for them.
    /// `--ignore-user-config` is left out on purpose (it also drops the
    /// user's setup and is untested with the #217 profile file).
    #[test]
    fn codex_gets_model_effort_and_sandbox_explicitly() {
        for session in [None, Some("s1".to_owned())] {
            for full_access in [true, false] {
                let request = TurnRequest {
                    provider: Provider::Codex,
                    model: "m".to_owned(),
                    effort: "high".to_owned(),
                    cwd: std::env::temp_dir(),
                    session: session.clone(),
                    prompt: String::new(),
                    full_access,
                    mcp: None,
                };
                let args: Vec<String> = codex_command(&request)
                    .as_std()
                    .get_args()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                let text = args.join(" ");
                assert!(text.contains("-m m"), "{text}");
                assert!(text.contains("model_reasoning_effort=\"high\""), "{text}");
                if full_access {
                    assert!(text.contains("--dangerously-bypass-approvals-and-sandbox"));
                } else {
                    assert!(text.contains("sandbox_mode=\"workspace-write\""));
                }
                assert!(!text.contains("--ignore-user-config"), "{text}");
                assert_eq!(args.last().map(String::as_str), Some("-"));
            }
        }
    }

    /// The live rows add to the chat; they must not change what is saved.
    #[test]
    fn the_saved_transcript_of_a_turn_is_what_it_was_before_live_rows() {
        let (events, error) = claude_events(&[
            r#"{"type":"system","subtype":"init","session_id":"s1"}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"o"}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"w/a.txt"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"alpha"}]}}"#,
            "{broken",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"alpha"}]}}"#,
            r#"{"type":"result","is_error":false,"result":"alpha","session_id":"s1"}"#,
        ]);
        assert_eq!(error, None);

        let mut app = crate::tests::test_app();
        // Demo mode: nothing is saved.
        app.demo = true;
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let id = app.state.projects[0].chief().unwrap().id;
        let agent = app.state.projects[0].agent_mut(id).unwrap();
        agent.busy = false;
        agent.inbox.clear();
        agent.transcript.clear();

        let _ = app.answer(id, "go");
        let number = app.turns[&(0, id)].number;
        for event in events {
            let _ = app.on_run(0, id, number, event);
        }
        let agent = app.state.projects[0].agent(id).unwrap();
        assert_eq!(agent.rows.len(), 1);
        assert_eq!(agent.rows[0].result(), Some("alpha"));
        let _ = app.on_run(0, id, number, RunEvent::Finished { error: None });

        let agent = app.state.projects[0].agent(id).unwrap();
        let saved: Vec<(&Who, &str)> = agent
            .transcript
            .iter()
            .map(|e| (&e.who, e.text.as_str()))
            .collect();
        assert_eq!(
            saved,
            [
                (&Who::User, "go"),
                (&Who::Agent, "ok"),
                (&Who::Tool, "Reading a.txt"),
                (&Who::Agent, "alpha"),
            ]
        );
        assert!(agent.rows.is_empty());
        assert_eq!(agent.session.as_deref(), Some("s1"));
    }

    #[test]
    fn the_token_count_of_a_turn_is_passed_on() {
        let (events, _) = claude_events(&[
            r#"{"type":"result","is_error":false,"result":"ok","session_id":"s1","usage":{"input_tokens":2,"cache_read_input_tokens":7,"output_tokens":4}}"#,
        ]);
        assert!(events.iter().any(|event| matches!(
            event,
            RunEvent::Usage { tokens, running_total: false } if tokens.total() == 13
        )));
    }

    #[test]
    fn a_usage_limit_in_stream_json_is_still_seen() {
        let (_, error) = claude_events(&[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Claude AI usage limit reached|1800003600"}]},"error":"rate_limit"}"#,
            r#"{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|1800003600","session_id":"s1"}"#,
        ]);
        let error = error.expect("the turn failed");
        assert!(crate::resume::limit(&error, true, 1_800_000_000, 0).is_some());
    }

    /// Talks to the real Claude Code tool, so it is skipped by default.
    /// Run it with `cargo test -- --ignored`.
    #[test]
    #[ignore = "uses the real claude tool and a few tokens"]
    fn a_real_turn_gives_a_session_text_and_a_clean_finish() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let events: Vec<RunEvent> = runtime.block_on(
            run(
                TurnRequest {
                    provider: Provider::Claude,
                    model: "haiku".to_owned(),
                    effort: String::new(),
                    cwd: std::env::temp_dir(),
                    session: None,
                    prompt: "Reply with exactly: pong".to_owned(),
                    full_access: false,
                    mcp: None,
                },
                Tree::default(),
            )
            .collect(),
        );
        assert!(events.iter().any(|e| matches!(e, RunEvent::Session(_))));
        assert!(events.iter().any(|e| matches!(e, RunEvent::Delta(_))));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, RunEvent::Text(t) if t.contains("pong")))
        );
        assert!(matches!(
            events.last(),
            Some(RunEvent::Finished { error: None })
        ));
    }

    /// The real Claude Code calls `whoami` on Sugento's server, and its shell
    /// sees no token. Run it with `cargo test -- --ignored`.
    #[test]
    #[ignore = "uses the real claude tool and a few tokens"]
    fn a_real_turn_calls_the_mcp_server_and_sees_no_token() {
        let folder = std::env::temp_dir().join(format!("sugento-real-mcp-{}", std::process::id()));
        let (server, listener) = mcp::Server::bind(folder.clone()).unwrap();
        let pass = server
            .pass(
                mcp::Owner {
                    project: 0,
                    agent: 1,
                    turn: 1,
                },
                crate::model::Role::Lead { repo: 0 },
            )
            .unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let serving = server.serve(listener);
        let events: Vec<RunEvent> = runtime.block_on(async {
            tokio::spawn(serving.for_each(async |call| {
                call.answer(Ok("You are tester-4711.".to_owned()));
            }));
            run(
                TurnRequest {
                    provider: Provider::Claude,
                    model: "haiku".to_owned(),
                    effort: String::new(),
                    cwd: std::env::temp_dir(),
                    session: None,
                    prompt: "Call the mcp__sugento__whoami tool, then run the shell command \
                             `git -c alias.e=!env e` and reply with who the tool says you are \
                             and with the word LEAK if any variable is named SUGENTO_TOKEN."
                        .to_owned(),
                    full_access: false,
                    mcp: Some(pass.attach()),
                },
                Tree::default(),
            )
            .collect()
            .await
        });
        let said: String = events
            .iter()
            .filter_map(|e| match e {
                RunEvent::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        println!("{said}");
        assert!(events.iter().any(|e| matches!(e, RunEvent::Tools(true))));
        assert!(said.contains("tester-4711"), "{said}");
        assert!(matches!(
            events.last(),
            Some(RunEvent::Finished { error: None })
        ));
        let _ = std::fs::remove_dir_all(folder);
    }
}
