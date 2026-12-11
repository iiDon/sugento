//! Runs one turn of an agent by launching the user's own command-line tool
//! (Claude Code, Codex or Gemini) and reading its JSON output line by line.
//!
//! The tools are already logged in to the user's subscription, so the app
//! never sees a password or a key.

use std::collections::VecDeque;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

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
    // Codex has no strict mode: each of the user's servers is switched off.
    if request.provider == Provider::Codex && request.mcp.is_some() {
        command.args(NO_PLUGINS);
        command.args(switched_off(&codex_servers(&request.cwd).await?)?);
    }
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
    }
    command
}

fn codex_command(request: &TurnRequest) -> Command {
    let mut command = Command::new("codex");
    // Our server and its token are in a profile of their own. The flag goes
    // before `exec`: `exec resume` does not take it.
    if let Some(profile) = request.mcp.as_ref().and_then(|a| profile(&a.config)) {
        command.args(["-p", profile]);
    }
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

/// The name Codex knows a profile file by.
fn profile(config: &Path) -> Option<&str> {
    config.file_name()?.to_str()?.strip_suffix(mcp::PROFILE)
}

/// Plugins bring servers of their own, which cannot be switched off by name.
const NO_PLUGINS: [&str; 2] = ["-c", "features.plugins=false"];

/// The names of the MCP servers Codex would load in this folder.
async fn codex_servers(cwd: &Path) -> Result<Vec<String>, String> {
    let failed = |why: String| format!("Could not list Codex's MCP servers: {why}");
    let output = Command::new("codex")
        .args(NO_PLUGINS)
        .args(["mcp", "list", "--json"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .env_remove("SUGENTO_TOKEN")
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(30), output)
        .await
        .map_err(|_| failed("no answer".to_owned()))?
        .map_err(|e| failed(e.to_string()))?;
    let list: Vec<Value> =
        serde_json::from_slice(&output.stdout).map_err(|e| failed(e.to_string()))?;
    Ok(enabled(&list))
}

/// Only these: Codex refuses to start when told to switch off one that is off
/// already and is not in its config file (one of its own).
fn enabled(list: &[Value]) -> Vec<String> {
    let on = list.iter().filter(|server| server["enabled"] != false);
    let names = on.filter_map(|server| server["name"].as_str());
    names.map(str::to_owned).collect()
}

/// The flags that switch these servers off, all but ours.
fn switched_off(servers: &[String]) -> Result<Vec<String>, String> {
    let mut flags = Vec::new();
    for name in servers.iter().filter(|name| *name != mcp::NAME) {
        // Anything else cannot be written in a `-c` key.
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if !name.chars().all(plain) {
            return Err(format!(
                "Codex's MCP server `{name}` cannot be switched off."
            ));
        }
        flags.push("-c".to_owned());
        flags.push(format!("mcp_servers.{name}.enabled=false"));
    }
    Ok(flags)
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
        "item.started" if item_kind == "mcp_tool_call" && item["server"] == mcp::NAME => {
            let name = format!(
                "mcp__{}__{}",
                mcp::NAME,
                item["tool"].as_str().unwrap_or("")
            );
            let line = describe_tool(&name, &item["arguments"]);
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
        assert!(
            command
                .get_envs()
                .any(|(name, value)| name == "SUGENTO_TOKEN" && value.is_none())
        );
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn codex_gets_our_server_and_the_users_are_switched_off() {
        let servers = ["jean", "sugento", "redis-local"].map(str::to_owned);
        assert_eq!(
            switched_off(&servers).unwrap(),
            [
                "-c",
                "mcp_servers.jean.enabled=false",
                "-c",
                "mcp_servers.redis-local.enabled=false"
            ]
        );
        assert!(switched_off(&["a.b".to_owned()]).is_err());
        let list = [
            serde_json::json!({"name": "a", "enabled": true}),
            serde_json::json!({"name": "codex_app", "enabled": false}),
        ];
        assert_eq!(enabled(&list), ["a"]);
    }

    /// Needs the real `codex` tool. Run with `cargo test -- --ignored codex`.
    #[test]
    #[ignore = "uses the real codex tool and a few tokens"]
    fn a_real_codex_turn_calls_the_mcp_server() {
        let folder =
            std::env::temp_dir().join(format!("sugento-real-codex-{}", std::process::id()));
        let (mut server, listener) = mcp::Server::bind(folder.clone()).unwrap();
        let home = std::env::var_os("CODEX_HOME").map(std::path::PathBuf::from);
        server.use_codex_home(home.unwrap_or_else(|| dirs::home_dir().unwrap().join(".codex")));
        let owner = mcp::Owner {
            project: 0,
            agent: 1,
            turn: 1,
        };
        let pass = server.pass_codex(owner, crate::model::Role::Chief).unwrap();
        let attach = pass.attach();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let events = runtime.block_on(async {
            let calls = server.serve(listener);
            tokio::spawn(calls.for_each(async |call| {
                call.answer(Ok("tester-4711".to_owned()));
            }));
            let request = TurnRequest {
                provider: Provider::Codex,
                // The account's default may be one `exec` refuses.
                model: std::env::var("CODEX_TEST_MODEL").unwrap_or_default(),
                cwd: folder.clone(),
                session: None,
                prompt: "Call the `whoami` tool of the sugento MCP server and answer with \
                         exactly what it returns."
                    .to_owned(),
                full_access: false,
                mcp: Some(attach.clone()),
            };
            run(request, Tree::default()).collect::<Vec<_>>().await
        });
        println!("{events:?}");
        assert!(server.listed(&attach.token));
        assert!(format!("{events:?}").contains("tester-4711"));
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn codex_gets_its_token_from_a_file_only() {
        let folder = std::env::temp_dir().join(format!("sugento-profile-{}", std::process::id()));
        let home = folder.join("codex");
        std::fs::create_dir_all(&home).unwrap();
        let (mut server, _listener) = mcp::Server::bind(folder.join("mcp")).unwrap();
        server.use_codex_home(home.clone());
        let owner = mcp::Owner {
            project: 0,
            agent: 1,
            turn: 1,
        };
        let pass = server.pass_codex(owner, crate::model::Role::Chief).unwrap();
        let attach = pass.attach();
        let text = std::fs::read_to_string(&attach.config).unwrap();
        let token = text.split("Bearer ").nth(1).unwrap();
        let token = token.split('"').next().unwrap().to_owned();
        let request = TurnRequest {
            provider: Provider::Codex,
            model: String::new(),
            cwd: folder.clone(),
            session: Some("s1".to_owned()),
            prompt: String::new(),
            full_access: true,
            mcp: Some(attach.clone()),
        };
        let (_, command) = command_for(&request);
        assert!(!format!("{:?}", command.as_std()).contains(&token));
        let envs = command.as_std().get_envs();
        for (name, value) in envs.filter_map(|(n, v)| Some((n, v?))) {
            assert!(!value.to_string_lossy().contains(&token), "{name:?}");
        }
        let args: Vec<_> = command.as_std().get_args().collect();
        assert_eq!(args[0], "-p");
        assert_eq!(args[2..4], ["exec", "resume"]);
        // Nothing else holds the token: no file for Claude was written.
        assert_eq!(std::fs::read_dir(folder.join("mcp")).unwrap().count(), 0);
        // A crash leaves the file; the next start removes it, and only ours.
        std::fs::write(home.join("config.toml"), "").unwrap();
        server.use_codex_home(home.clone());
        assert!(!attach.config.exists());
        assert!(home.join("config.toml").exists());
        let _ = std::fs::remove_dir_all(folder);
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
