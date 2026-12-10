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

use crate::model::Provider;

/// What agents may do without asking when "full access" is off: read, edit
/// files, and run git and the GitHub tool.
const SAFE_TOOLS: &str =
    "Read,Glob,Grep,Edit,Write,Bash(git *),Bash(gh *),PowerShell(git *),PowerShell(gh *)";

#[derive(Clone, Debug)]
pub struct TurnRequest {
    pub provider: Provider,
    pub model: String,
    pub cwd: PathBuf,
    pub session: Option<String>,
    pub prompt: String,
    pub full_access: bool,
}

#[derive(Clone, Debug)]
pub enum RunEvent {
    /// The tool's session id; the next turn passes it back to continue the chat.
    Session(String),
    /// A few words of a message that is still being written.
    Delta(String),
    /// A finished piece of text the agent wrote.
    Text(String),
    /// A short line about what the agent is doing, such as "Editing main.rs".
    Tool(String),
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
}

enum Step {
    Start(TurnRequest),
    Running(Box<Running>),
    End,
}

/// The events of one turn, as a stream. Dropping the stream stops the tool.
pub fn run(request: TurnRequest) -> impl Stream<Item = RunEvent> + Send + 'static {
    stream::unfold(Step::Start(request), next)
}

async fn next(mut step: Step) -> Option<(RunEvent, Step)> {
    loop {
        match step {
            Step::End => return None,
            Step::Start(request) => match start(&request).await {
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
                    Ok(Some(line)) => {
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

async fn start(request: &TurnRequest) -> Result<Running, String> {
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
        .env_remove("CLAUDE_CODE_ENTRYPOINT");
    // No black console window for each agent.
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);

    let mut child = command.spawn().map_err(|error| {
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
    })
}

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
    if let Some(session) = &request.session {
        command.args(["--resume", session]);
    }
    if request.full_access {
        command.args(["--permission-mode", "bypassPermissions"]);
    } else {
        command.args([
            "--permission-mode",
            "acceptEdits",
            "--allowedTools",
            SAFE_TOOLS,
        ]);
    }
    command
}

fn codex_command(request: &TurnRequest) -> Command {
    let mut command = Command::new("codex");
    command.arg("exec");
    if let Some(session) = &request.session {
        command.args(["resume", session]);
    }
    command.args(["--json", "--skip-git-repo-check"]);
    if !request.model.is_empty() {
        command.args(["-m", &request.model]);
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
        "result" => flush_partial(running),
        _ => {}
    }
}

async fn finish(mut running: Running) -> RunEvent {
    let status = running.child.wait().await;
    let stderr = match running.stderr.take() {
        Some(handle) => handle.await.unwrap_or_default(),
        None => String::new(),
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
        Provider::Claude => read_claude(&value, running),
        Provider::Codex => read_codex(&value, running),
        Provider::Gemini => read_gemini(&value, running),
    }
}

fn read_claude(value: &Value, running: &mut Running) {
    let kind = value["type"].as_str().unwrap_or_default();
    match kind {
        "system" => {
            if let Some(id) = value["session_id"].as_str() {
                running.pending.push_back(RunEvent::Session(id.to_owned()));
            }
        }
        "assistant" => {
            let Some(parts) = value["message"]["content"].as_array() else {
                return;
            };
            for part in parts {
                match part["type"].as_str().unwrap_or_default() {
                    "text" => {
                        if let Some(text) = part["text"].as_str() {
                            running.pending.push_back(RunEvent::Text(text.to_owned()));
                        }
                    }
                    "tool_use" => {
                        let name = part["name"].as_str().unwrap_or("tool");
                        let line = describe_tool(name, &part["input"]);
                        running.pending.push_back(RunEvent::Tool(line));
                    }
                    _ => {}
                }
            }
        }
        // Words arriving while the message is still being written.
        "stream_event" => {
            let event = &value["event"];
            if event["type"].as_str() == Some("content_block_delta")
                && let Some(piece) = event["delta"]["text"].as_str()
            {
                running.pending.push_back(RunEvent::Delta(piece.to_owned()));
            }
        }
        "result" => {
            if let Some(id) = value["session_id"].as_str() {
                running.pending.push_back(RunEvent::Session(id.to_owned()));
            }
            if value["is_error"].as_bool().unwrap_or(false) {
                let text = value["result"].as_str().unwrap_or("The turn failed.");
                running.error = Some(text.to_owned());
            }
        }
        _ => {}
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
    use iced::futures::StreamExt;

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
            run(TurnRequest {
                provider: Provider::Claude,
                model: "haiku".to_owned(),
                cwd: std::env::temp_dir(),
                session: None,
                prompt: "Reply with exactly: pong".to_owned(),
                full_access: false,
            })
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
}
