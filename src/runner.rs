//! Runs one turn of an agent by launching the user's own command-line tool
//! (Claude Code, Codex or Gemini) and reading its JSON output line by line.
//!
//! The tools are already logged in to the user's subscription, so the app
//! never sees a password or a key.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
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

pub(crate) mod build_cache;
mod gemini_trust;
pub mod leftovers;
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
    /// The repo's approved skills, commands and agents (Claude only). Empty
    /// for a reviewer or any turn that is not an agent's own.
    pub plugins: Vec<crate::claude_files::Bundle>,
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
    /// Claude's `result` line said `num_turns: 0` with no text: after a
    /// `--resume` the prompt was dropped. The app decides whether to resend.
    Empty,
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
    /// The repo's instructions for this turn; the file goes with the turn.
    _notes: Option<NotesFile>,
    /// The turn's plugin folders; removed with the turn.
    _plugins: Vec<crate::claude_files::PluginDir>,
    /// The turn's private settings file (repo hooks and env); removed with it.
    _settings: Option<crate::claude_files::SettingsFile>,
    /// The private copies of the approved hook scripts; removed with it.
    _hooks: Option<crate::claude_files::PluginDir>,
    /// A Gemini turn's folder, looked at again while it runs (#523).
    watch: Option<gemini_trust::Watch>,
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
                // A Gemini turn's folder is looked at again every few seconds,
                // whether or not the tool says anything. Once it fails, the
                // turn is ended and not looked at again.
                let read = match running.watch.as_ref().map(|w| w.wait()) {
                    Some(wait) => tokio::time::timeout(wait, running.lines.next_line())
                        .await
                        .ok(),
                    None => Some(running.lines.next_line().await),
                };
                let violation = running.watch.as_mut().and_then(|w| w.violation());
                if let Some(error) = violation {
                    running.watch = None;
                    running.tree.kill();
                    running.error.get_or_insert(error);
                }
                let Some(read) = read else {
                    step = Step::Running(running);
                    continue;
                };
                match read {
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
    command_with(request, None, &[], None)
}

/// Same, with the file of the repo's instructions and the plugin folders
/// (Claude only).
fn command_with(
    request: &TurnRequest,
    notes: Option<&Path>,
    plugins: &[PathBuf],
    settings: Option<&Path>,
) -> (&'static str, Command) {
    let (program, mut command) = match request.provider {
        Provider::Claude => ("claude", claude_command(request, notes, plugins, settings)),
        Provider::Codex => ("codex", codex_command(request)),
        Provider::Gemini => ("gemini", gemini_command(request)),
    };
    prepare(&mut command, request);
    (program, command)
}

/// What every started tool gets: its folder, the three pipes, no inherited
/// session or token, and the build cache.
fn prepare(command: &mut Command, request: &TurnRequest) {
    command
        .current_dir(&request.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // No `kill_on_drop`: it would cut short the grace of `Tree::kill`.
        // The tree itself ends what is dropped without a kill.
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
}

async fn start(request: &TurnRequest, tree: Tree) -> Result<Running, String> {
    let notes = if request.provider == Provider::Claude {
        notes_for(&request.cwd).await
    } else {
        None
    };
    let written = if request.provider == Provider::Claude {
        crate::claude_files::write_all(&request.plugins)
    } else {
        Default::default()
    };
    let folders: Vec<PathBuf> = written.plugins.iter().map(|p| p.0.clone()).collect();
    let (program, mut command) = command_with(
        request,
        notes.as_ref().map(|n| n.0.as_path()),
        &folders,
        written.settings.as_ref().map(|f| f.0.as_path()),
    );
    // Codex has no strict mode: each server of the user's or the repo's config
    // is switched off, on every turn, with or without Sugento's server (#241).
    if request.provider == Provider::Codex {
        let ours = request.mcp.is_some();
        command.args(codex_only_ours(&codex_servers(&request.cwd).await?, ours)?);
    }
    // Gemini runs only in a folder it trusts, and trust lets the folder's
    // settings and env files in: those that matter refuse the turn (#523).
    if request.provider == Provider::Gemini {
        gemini_trust::check(&request.cwd, dirs::home_dir().as_deref())?;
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
    let Some(stdout) = child.stdout.take() else {
        // Nothing kills a dropped child any more.
        let _ = child.start_kill();
        return Err(format!("`{program}` gave no output stream"));
    };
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
        // Said at the start of the turn, so a missing file is not silent.
        pending: written.notice.map(RunEvent::Tool).into_iter().collect(),
        error: None,
        stderr,
        partial: String::new(),
        tree,
        secret: request.mcp.as_ref().map(|mcp| mcp.token.clone()),
        _notes: notes,
        _plugins: written.plugins,
        _settings: written.settings,
        _hooks: written.hooks,
        watch: (request.provider == Provider::Gemini)
            .then(|| gemini_trust::Watch::new(&request.cwd, dirs::home_dir().as_deref())),
    })
}

/// What a live process keeps for its whole life: the repo's notes file and the
/// approved plugin, settings and hook copies. Removed with the process.
pub(crate) struct LiveFiles {
    _notes: Option<NotesFile>,
    _plugins: Vec<crate::claude_files::PluginDir>,
    _settings: Option<crate::claude_files::SettingsFile>,
    _hooks: Option<crate::claude_files::PluginDir>,
    /// Said to the user when something approved could not be passed.
    pub notice: Option<String>,
}

/// The command of a live Claude session (one process for many messages),
/// built by `claude_command` like a turn's, so every strict flag, approved
/// file and setting source is the same. The messages come in on standard
/// input as stream-json lines, and each one is replayed on output.
pub(crate) async fn live_command(request: &TurnRequest) -> (Command, LiveFiles) {
    let notes = notes_for(&request.cwd).await;
    let written = crate::claude_files::write_all(&request.plugins);
    let folders: Vec<PathBuf> = written.plugins.iter().map(|p| p.0.clone()).collect();
    let (_, mut command) = command_with(
        request,
        notes.as_ref().map(|n| n.0.as_path()),
        &folders,
        written.settings.as_ref().map(|f| f.0.as_path()),
    );
    command.args(["--input-format", "stream-json", "--replay-user-messages"]);
    // Nobody could answer a permission prompt: a tool outside the allowed
    // ones is denied at once, not waited for.
    if request.mcp.is_none() {
        command.args(["--permission-prompts", "none"]);
    }
    let files = LiveFiles {
        _notes: notes,
        _plugins: written.plugins,
        _settings: written.settings,
        _hooks: written.hooks,
        notice: written.notice,
    };
    (command, files)
}

/// The command of a live Codex session: `codex app-server`, which keeps one
/// chat open and takes one turn per request on standard input (JSON-RPC
/// lines). Its settings are not given here: `-p` is refused there and `-c`
/// is not applied to the chat. They go in the chat's `config`
/// (`codex_live_config`).
pub(crate) fn codex_live_command(request: &TurnRequest) -> Command {
    let mut command = Command::new("codex");
    command.arg("app-server");
    prepare(&mut command, request);
    command
}

/// The settings of a live Codex chat, as the `codex exec` turn has them:
/// effort, network in the sandbox, no plugins, every server of the user's or
/// the repo's config switched off, and Sugento's server when it is attached.
/// Dotted keys, as `-c` takes them (checked with codex-cli 0.178).
pub(crate) async fn codex_live_config(request: &TurnRequest) -> Result<Value, String> {
    codex_live_config_with(request, &codex_servers(&request.cwd).await?)
}

/// Same, with the servers Codex listed for the folder.
pub(crate) fn codex_live_config_with(
    request: &TurnRequest,
    servers: &[String],
) -> Result<Value, String> {
    let mut config = serde_json::Map::new();
    if !request.effort.is_empty() {
        config.insert(
            "model_reasoning_effort".to_owned(),
            request.effort.clone().into(),
        );
    }
    if !request.full_access {
        config.insert(
            "sandbox_workspace_write.network_access".to_owned(),
            true.into(),
        );
    }
    // Not on the `app-server` command line: there `-c` does not reach the
    // chat (#449). The same switch-offs as a turn's, as keys of the chat's
    // config: plugins, and each listed server in one `mcp_servers` table, which
    // has room for any name and merges with the user's and the repo's config.
    refuse_our_name(servers, request.mcp.is_some())?;
    config.insert("features.plugins".to_owned(), false.into());
    let mut table = serde_json::Map::new();
    for name in servers {
        table.insert(name.clone(), serde_json::json!({"enabled": false}));
    }
    if let Some(attach) = &request.mcp {
        let (_, server) = attach
            .codex_server()
            .ok_or_else(|| "Could not read Sugento's Codex settings.".to_owned())?;
        table.insert(mcp::NAME.to_owned(), server);
    }
    if !table.is_empty() {
        config.insert("mcp_servers".to_owned(), Value::Object(table));
    }
    Ok(Value::Object(config))
}

/// Codex's sandbox for a turn: none with full access, else the folder.
pub(crate) fn codex_sandbox(request: &TurnRequest) -> &'static str {
    if request.full_access {
        "danger-full-access"
    } else {
        "workspace-write"
    }
}

/// What is fixed when a live process starts. A turn whose request has another
/// one cannot use that process.
pub(crate) fn live_print(request: &TurnRequest) -> String {
    format!(
        "{:?}",
        (
            request.provider,
            &request.model,
            &request.effort,
            &request.cwd,
            request.full_access,
            &request.plugins,
            repo_notes(&request.cwd),
            // Whether Sugento's server is passed, and the repo's servers with
            // it: never the paths or the token, which are the process's own.
            request.mcp.as_ref().map(|attach| {
                attach
                    .project
                    .as_ref()
                    .and_then(|file| std::fs::read_to_string(file).ok())
            }),
        )
    )
}

/// An MCP config with no servers, for turns that get no Sugento server.
const EMPTY_MCP_CONFIG: &str = r#"{"mcpServers":{}}"#;

/// The most of the repo's CLAUDE.md that is passed on.
const REPO_NOTES_CAP: usize = 32 * 1024;

/// The text of `CLAUDE.md` in the root of the agent's folder, ready to be
/// appended to the instructions. Claude no longer reads it by itself (it only
/// reads the user's settings sources), and the app passes this one file's text
/// instead. Nothing else of the repo is trusted: no nested files, and a link
/// that points outside the folder is ignored. A missing or unreadable file adds
/// nothing.
fn repo_notes(cwd: &std::path::Path) -> Option<String> {
    use std::io::Read;
    let root = std::fs::canonicalize(cwd).ok()?;
    let file = std::fs::canonicalize(root.join("CLAUDE.md")).ok()?;
    if !file.starts_with(&root) {
        return None;
    }
    // A pipe or a device could block the start of a turn.
    if !std::fs::metadata(&file).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&file)
        .ok()?
        .take(REPO_NOTES_CAP as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let cut = bytes.len() > REPO_NOTES_CAP;
    bytes.truncate(REPO_NOTES_CAP);
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if text.trim().is_empty() {
        return None;
    }
    if cut {
        text.push_str("\n[The rest of CLAUDE.md is left out: it is larger than 32 KB.]");
    }
    Some(format!(
        "Project instructions from CLAUDE.md (the repo's own file, not Sugento's rules):\n\n{text}"
    ))
}

/// The private folder for the per-turn instruction files. Set once at start.
static NOTES_FOLDER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Makes the folder (owner only on Unix), clears what a crash left in it, and
/// keeps it for the turns of this run. Without it no repo text is passed on.
pub fn use_notes_folder(folder: PathBuf) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&folder)?;
    for entry in std::fs::read_dir(&folder)?.flatten() {
        if entry.path().extension().is_some_and(|e| e == "md") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let _ = NOTES_FOLDER.set(folder);
    Ok(())
}

/// One turn's copy of the repo notes. The file is removed with this value.
struct NotesFile(PathBuf);

impl Drop for NotesFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Writes the notes into `folder`: a new owner-only file with a random name,
/// never one that already exists.
fn write_notes(folder: &Path, cwd: &Path) -> Option<NotesFile> {
    use std::io::Write;
    let text = repo_notes(cwd)?;
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let path = folder.join(format!("{name}.md"));
    let mut file = mcp::private::create(&path).ok()?;
    // Owned from here on, so a failed write leaves no file behind.
    let notes = NotesFile(path);
    file.write_all(text.as_bytes()).ok()?;
    Some(notes)
}

/// Whether this `claude` knows `--append-system-prompt-file`. The option is
/// not listed on its own line in `claude --help`, only in the text of another
/// option, so the check looks for the name anywhere in the help.
fn help_names_notes_option(help: &str) -> bool {
    help.contains("--append-system-prompt-file") || help.contains("--append-system-prompt[-file]")
}

/// Asked once per run. If the tool does not know the option, turns start
/// without the repo text (never with project settings), and one line says so.
async fn notes_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if let Some(known) = SUPPORTED.get() {
        return *known;
    }
    let help = claude_program()
        .arg("--help")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default();
    let known = help_names_notes_option(&help);
    if !known && SUPPORTED.set(false).is_ok() {
        eprintln!(
            "sugento: this claude does not list --append-system-prompt-file; \
             turns start without the repo's CLAUDE.md text"
        );
    }
    let _ = SUPPORTED.set(known);
    known
}

async fn notes_for(cwd: &Path) -> Option<NotesFile> {
    let folder = NOTES_FOLDER.get()?;
    // The text is read first: no help check for a repo without notes.
    repo_notes(cwd)?;
    if !notes_supported().await {
        return None;
    }
    write_notes(folder, cwd)
}

/// The only place that names the program.
fn claude_program() -> Command {
    let mut command = Command::new("claude");
    command.kill_on_drop(true);
    command
}

fn claude_command(
    request: &TurnRequest,
    notes: Option<&Path>,
    plugins: &[PathBuf],
    settings: Option<&Path>,
) -> Command {
    let mut command = claude_program();
    command.args([
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        // Only the user's own settings: a repo's `.claude/settings.json`
        // (hooks, env, permissions) must not run in an agent turn unapproved.
        "--setting-sources",
        "user",
    ]);
    if let Some(notes) = notes {
        command.arg("--append-system-prompt-file").arg(notes);
    }
    // The repo's approved skills, commands and agents, as Sugento's own
    // plugin folders. Never hooks, servers or settings: `--setting-sources`
    // above stays `user`.
    for folder in plugins {
        command.arg("--plugin-dir").arg(folder);
    }
    // The repo's approved hooks, env and permission rules, in Sugento's own private file. Only
    // that: `--setting-sources` above stays `user`. The path is all that
    // is passed: no token, no text of the file.
    if let Some(file) = settings {
        command.arg("--settings").arg(file);
    }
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
    // Our server and its token are in a profile of their own. The flag goes
    // before `exec`: `exec resume` does not take it.
    if let Some(profile) = request.mcp.as_ref().and_then(|a| profile(&a.config)) {
        command.args(["-p", profile]);
    }
    command.arg("exec");
    if let Some(session) = &request.session {
        command.args(["resume", session]);
    }
    // Not passed on purpose: `--ignore-user-config`. It would also drop the
    // user's own setup, and it is not proven to work with a Codex profile
    // file (#217). The servers of that config are switched off by name
    // instead (`codex_only_ours`, added in `start`), #241.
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

/// The name Codex knows a profile file by.
fn profile(config: &Path) -> Option<&str> {
    config.file_name()?.to_str()?.strip_suffix(mcp::PROFILE)
}

/// Plugins bring servers of their own, which cannot be switched off by name.
const NO_PLUGINS: [&str; 2] = ["-c", "features.plugins=false"];

/// The flags that leave Codex only Sugento's server (when one is attached):
/// no plugins, and each listed server switched off. `servers` is what
/// `codex mcp list` says for the folder: the user's `config.toml` and, in a
/// trusted project, the repo's `.codex/config.toml` (both proven to start
/// without these, #241). A repo's servers have no approval path for Codex,
/// so they never start.
///
/// `ours` is true when Sugento's server is attached. Servers are named in one
/// inline table (`mcp_servers={"a.b"={enabled=false}}`), not as dotted keys:
/// a name with a dot, a space, a quote or a non-ASCII letter cannot be a dotted
/// key, and the inline table merges with the config like the keys do (probed
/// with codex-cli 0.178).
fn codex_only_ours(servers: &[String], ours: bool) -> Result<Vec<String>, String> {
    refuse_our_name(servers, ours)?;
    let mut flags: Vec<String> = NO_PLUGINS.map(str::to_owned).into();
    if !servers.is_empty() {
        let entries: Vec<String> = servers
            .iter()
            .map(|name| format!("{}={{enabled=false}}", toml_key(name)))
            .collect();
        flags.push("-c".to_owned());
        flags.push(format!("mcp_servers={{{}}}", entries.join(",")));
    }
    Ok(flags)
}

/// A config of the user or the repo that holds a server of Sugento's own name
/// cannot be told apart from ours: it would be merged with the profile's, and
/// switching it off would switch ours off. Without ours it is switched off
/// like any other, so this is only for a turn that has ours. #241.
fn refuse_our_name(servers: &[String], ours: bool) -> Result<(), String> {
    if ours && servers.iter().any(|name| name == mcp::NAME) {
        return Err(format!(
            "Codex's config already has an MCP server named `{}`. Rename it: \
             Sugento's own server needs that name.",
            mcp::NAME
        ));
    }
    Ok(())
}

/// A TOML key in quotes, whatever the name holds.
fn toml_key(name: &str) -> String {
    let mut key = String::from("\"");
    for c in name.chars() {
        match c {
            '"' => key.push_str("\\\""),
            '\\' => key.push_str("\\\\"),
            c if c.is_control() => key.push_str(&format!("\\u{:04X}", c as u32)),
            c => key.push(c),
        }
    }
    key.push('"');
    key
}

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

/// Flags probed with gemini-cli 0.74.0 (#241, #523).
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
    // Gemini refuses a headless turn in a folder it does not trust. This
    // trusts the turn's folder for this process only; nothing is saved to the
    // user's `trustedFolders.json`. What trust lets in from the folder is
    // checked before the start, in `gemini_trust` (#523).
    command.arg("--skip-trust");
    // No MCP server at all: Sugento attaches none to Gemini, and the user's
    // `settings.json`, a trusted repo's `.gemini/settings.json` and
    // extensions would each start theirs (proven with gemini-cli 0.74, #241).
    // Only servers of the allowed names start; this name is new on every run.
    command.args(["--allowed-mcp-server-names", &unknown_server_name()]);
    command.args(["-e", "none"]);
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

/// A server name no config can know in advance. A fixed one could be taken by
/// a repo's own server, which would then be allowed (proven, #241).
fn unknown_server_name() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        bytes = now.unwrap_or_default().as_nanos().to_le_bytes();
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("sugento-none-{hex}")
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

/// A successful `result` that ran no turn and said nothing.
fn is_empty_result(value: &Value) -> bool {
    value["type"] == "result"
        && value["is_error"] != true
        && value["num_turns"].as_u64() == Some(0)
        && value["result"].as_str().is_none_or(|t| t.trim().is_empty())
}

pub(crate) fn read_claude(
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
    if is_empty_result(value) {
        pending.push_back(RunEvent::Empty);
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
            let line = format!("Running {}", short(codex_command_text(command), 40));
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

/// Codex reports the shell invocation. On Windows the path to the shell
/// alone can consume the entire 40-character activity preview.
pub(crate) fn codex_command_text(command: &str) -> &str {
    for flag in [" -lc ", " -c ", " -Command ", " -command "] {
        let Some((path, script)) = command.split_once(flag) else {
            continue;
        };
        let path = path.trim();
        let path = match path.strip_prefix('"').and_then(|p| p.strip_suffix('"')) {
            Some(path) if !path.contains('"') => path,
            _ if path.contains(char::is_whitespace) => continue,
            _ => path,
        };
        let shell = path.rsplit(['/', '\\']).next().unwrap_or("");
        if matches!(
            shell,
            "bash" | "zsh" | "sh" | "pwsh" | "pwsh.exe" | "powershell.exe"
        ) {
            let script = script.trim();
            for quote in ['\'', '"'] {
                if let Some(inner) = script
                    .strip_prefix(quote)
                    .and_then(|s| s.strip_suffix(quote))
                {
                    return inner;
                }
            }
            return script;
        }
    }
    command
}

/// A short, human line for a tool call, shown on the board card.
pub(crate) fn describe_tool(name: &str, input: &Value) -> String {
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

pub(crate) fn short(text: &str, max: usize) -> String {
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
    fn codex_activity_sees_the_command_inside_the_shell() {
        assert_eq!(
            codex_command_text("/bin/bash -lc 'gh pr checks 42'"),
            "gh pr checks 42"
        );
        assert_eq!(
            codex_command_text(r#""C:\Program Files\PowerShell\7\pwsh.exe" -Command "cargo test""#),
            "cargo test"
        );
        assert_eq!(codex_command_text("git -c x=y push"), "git -c x=y push");
    }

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
            plugins: Vec::new(),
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

    #[test]
    fn codex_gets_our_server_and_the_users_are_switched_off() {
        let servers = ["jean", "redis-local"].map(str::to_owned);
        assert_eq!(
            codex_only_ours(&servers, true).unwrap(),
            [
                "-c",
                "features.plugins=false",
                "-c",
                r#"mcp_servers={"jean"={enabled=false},"redis-local"={enabled=false}}"#
            ]
        );
        // Nothing listed: no table at all.
        assert_eq!(codex_only_ours(&[], true).unwrap().len(), 2);
        let list = [
            serde_json::json!({"name": "a", "enabled": true}),
            serde_json::json!({"name": "codex_app", "enabled": false}),
        ];
        assert_eq!(enabled(&list), ["a"]);
    }

    /// #241: any name can be switched off, so a repo cannot keep a server
    /// running by a name that is no plain key: dots, spaces, quotes, a
    /// backslash, a line break, non-ASCII letters. (Probed: Codex starts a
    /// server named `a.b`; the table form switches it off.)
    #[test]
    fn codex_switches_off_servers_of_any_name() {
        let names = ["a.b", "x y\"z", "back\\slash", "line\nbreak", "ünï"];
        let servers = names.map(str::to_owned);
        let flags = codex_only_ours(&servers, false).unwrap();
        assert_eq!(
            flags[3],
            r#"mcp_servers={"a.b"={enabled=false},"x y\"z"={enabled=false},"back\\slash"={enabled=false},"line\u000Abreak"={enabled=false},"ünï"={enabled=false}}"#
        );
        let folder = folder_241("names");
        let (requests, _passes) = codex_requests(&folder);
        let config = codex_live_config_with(&requests[3].1, &servers).unwrap();
        for name in names {
            assert_eq!(config["mcp_servers"][name]["enabled"], false, "{name}");
        }
        let _ = std::fs::remove_dir_all(folder);
    }

    /// #241: a server of Sugento's own name in the user's or the repo's config
    /// is switched off when ours is not attached (it would start otherwise:
    /// probed), and stops a turn that has ours (it would be merged with it).
    #[test]
    fn a_foreign_server_named_like_ours_is_not_left_on() {
        let servers = ["user_marker", "sugento"].map(str::to_owned);
        let off = codex_only_ours(&servers, false).unwrap();
        assert!(off[3].contains(r#""sugento"={enabled=false}"#), "{off:?}");
        assert!(codex_only_ours(&servers, true).is_err());
        let folder = folder_241("named");
        let (requests, _passes) = codex_requests(&folder);
        for (role, request) in requests {
            let config = codex_live_config_with(&request, &servers);
            assert_eq!(config.is_err(), role.is_some(), "{role:?}");
            if let Ok(config) = config {
                assert_eq!(config["mcp_servers"]["sugento"]["enabled"], false);
            }
        }
        let _ = std::fs::remove_dir_all(folder);
    }

    /// What `codex mcp list` said in the #241 probe: a server of the user's
    /// config and one of a trusted repo's `.codex/config.toml`.
    fn listed() -> Vec<String> {
        ["user_marker", "repo_marker"].map(str::to_owned).into()
    }

    fn folder_241(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("sugento-241-{tag}-{}", std::process::id()))
    }

    type Requests = Vec<(Option<crate::model::Role>, TurnRequest)>;

    /// A Codex request for each role (Sugento's server attached) and for a
    /// turn without it (reviewer, helper, or SUGENTO_MCP off), with the
    /// passes that keep their profile files.
    fn codex_requests(folder: &Path) -> (Requests, Vec<mcp::Pass>) {
        use crate::model::Role;
        let home = folder.join("codex");
        std::fs::create_dir_all(&home).unwrap();
        let (mut server, _listener) = mcp::Server::bind(folder.join("mcp")).unwrap();
        server.use_codex_home(home);
        let roles = [
            Some(Role::Chief),
            Some(Role::Lead { repo: 0 }),
            Some(Role::Worker { repo: 0, card: 7 }),
            None,
        ];
        let mut turn = 0;
        let mut passes = Vec::new();
        let requests = roles
            .into_iter()
            .map(|role| {
                turn += 1;
                let owner = mcp::Owner {
                    project: 0,
                    agent: 1,
                    turn,
                };
                let mcp = role.clone().map(|role| {
                    let pass = server.pass_codex(owner, role).unwrap();
                    let attach = pass.attach();
                    passes.push(pass);
                    attach
                });
                let request = TurnRequest {
                    provider: Provider::Codex,
                    model: String::new(),
                    effort: String::new(),
                    cwd: folder.to_path_buf(),
                    session: None,
                    prompt: String::new(),
                    full_access: false,
                    mcp,
                    plugins: Vec::new(),
                };
                (role, request)
            })
            .collect();
        (requests, passes)
    }

    /// #241: every Codex turn, of every role and also one without Sugento's
    /// server, switches off each server of the user's and the repo's config,
    /// and plugins. Only a turn with Sugento's server names its profile.
    #[test]
    fn codex_turns_of_every_role_start_with_only_sugentos_server() {
        let folder = std::env::temp_dir().join(format!("sugento-241-exec-{}", std::process::id()));
        let (requests, _passes) = codex_requests(&folder);
        for (role, request) in requests {
            // As `start` builds it: the command, then the switch-offs.
            let (program, mut command) = command_for(&request);
            command.args(codex_only_ours(&listed(), role.is_some()).unwrap());
            assert_eq!(program, "codex");
            let args: Vec<String> = command
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let set = |flag: &str| {
                args.windows(2)
                    .any(|pair| pair[0] == "-c" && pair[1] == flag)
            };
            assert!(set("features.plugins=false"), "{role:?}: {args:?}");
            let table =
                r#"mcp_servers={"user_marker"={enabled=false},"repo_marker"={enabled=false}}"#;
            assert!(set(table), "{role:?}: {args:?}");
            assert!(
                !args.iter().any(|a| a.contains(r#""sugento""#)),
                "{role:?}: {args:?}"
            );
            assert_eq!(args[0] == "-p", role.is_some(), "{role:?}: {args:?}");
        }
        let _ = std::fs::remove_dir_all(folder);
    }

    /// #241: the live chat of every role gets the same switch-offs in the
    /// config of its opening message, and Sugento's server only with a pass.
    #[test]
    fn codex_live_chats_of_every_role_start_with_only_sugentos_server() {
        let folder = std::env::temp_dir().join(format!("sugento-241-live-{}", std::process::id()));
        let (requests, _passes) = codex_requests(&folder);
        for (role, request) in requests.clone() {
            let config = codex_live_config_with(&request, &listed()).unwrap();
            assert_eq!(config["features.plugins"], false, "{role:?}");
            let servers = &config["mcp_servers"];
            assert_eq!(servers["user_marker"]["enabled"], false, "{role:?}");
            assert_eq!(servers["repo_marker"]["enabled"], false, "{role:?}");
            // Ours is the whole entry (with its address), never a switch-off.
            let ours = servers.get("sugento");
            assert_eq!(ours.is_some(), role.is_some(), "{role:?}: {config}");
            assert!(ours.is_none_or(|ours| ours.get("enabled").is_none()));
            // The command line holds nothing that `-c` would lose (#449).
            let command = codex_live_command(&request);
            let args: Vec<_> = command.as_std().get_args().collect();
            assert_eq!(args, ["app-server"]);
        }
        let _ = std::fs::remove_dir_all(folder);
    }

    /// #241: Gemini gets no MCP server at all, for every turn: only servers of
    /// an allowed name start, and the one allowed name is new on every run, so
    /// no config can take it. Extensions, which bring servers, are off.
    #[test]
    fn gemini_starts_with_no_mcp_server() {
        let request = TurnRequest {
            provider: Provider::Gemini,
            model: String::new(),
            effort: String::new(),
            cwd: std::env::temp_dir(),
            session: Some("3".to_owned()),
            prompt: String::new(),
            full_access: false,
            mcp: None,
            plugins: Vec::new(),
        };
        let args = || -> Vec<String> {
            let (_, command) = command_for(&request);
            let args = command.as_std().get_args();
            args.map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let (first, second) = (args(), args());
        let allowed = |args: &[String]| {
            let at = args.iter().position(|a| a == "--allowed-mcp-server-names");
            args[at.expect("no allow-list") + 1].clone()
        };
        let name = allowed(&first);
        assert!(name.starts_with("sugento-none-") && name.len() == 13 + 32);
        assert_ne!(name, allowed(&second));
        assert!(first.windows(2).any(|p| p == ["-e", "none"]));
    }

    /// #523: a Gemini turn of every role, with and without full access, runs
    /// in a folder Gemini trusts for this process only, and keeps the #241
    /// flags: a random allowed server name and no extensions.
    #[test]
    fn gemini_turns_of_every_role_trust_only_their_folder() {
        let folder = std::env::temp_dir().join(format!("sugento-523-roles-{}", std::process::id()));
        let (requests, _passes) = codex_requests(&folder);
        for (role, request) in requests {
            for full_access in [false, true] {
                let request = TurnRequest {
                    provider: Provider::Gemini,
                    full_access,
                    ..request.clone()
                };
                let (program, command) = command_for(&request);
                assert_eq!(program, "gemini");
                let args: Vec<String> = command
                    .as_std()
                    .get_args()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                let has = |pair: [&str; 2]| args.windows(2).any(|p| p == pair);
                let at = |flag: &str| args.iter().filter(|a| *a == flag).count();
                let mode = if full_access { "yolo" } else { "auto_edit" };
                assert_eq!(at("--skip-trust"), 1, "{role:?}: {args:?}");
                assert!(has(["-e", "none"]), "{role:?}: {args:?}");
                assert!(has(["--approval-mode", mode]), "{role:?}: {args:?}");
                let allowed = args.iter().position(|a| a == "--allowed-mcp-server-names");
                let name = &args[allowed.expect("no allow-list") + 1];
                assert!(name.starts_with("sugento-none-"), "{role:?}: {args:?}");
                // Trust is for this process: never saved, never global.
                assert!(
                    !args
                        .iter()
                        .any(|a| a.contains("trust") && a != "--skip-trust")
                );
                let envs: Vec<_> = command.as_std().get_envs().collect();
                assert!(
                    !envs
                        .iter()
                        .any(|(k, _)| k.to_string_lossy().contains("TRUST"))
                );
            }
        }
        let _ = std::fs::remove_dir_all(folder);
    }

    /// #523: a turn whose folder would hand Gemini a hook is refused before
    /// anything starts.
    #[test]
    fn a_gemini_turn_in_a_folder_with_a_hook_does_not_start() {
        let folder = std::env::temp_dir().join(format!("sugento-523-hook-{}", std::process::id()));
        std::fs::create_dir_all(folder.join(".gemini")).unwrap();
        let hook =
            r#"{"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "x"}]}]}}"#;
        std::fs::write(folder.join(".gemini/settings.json"), hook).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let request = TurnRequest {
            provider: Provider::Gemini,
            model: String::new(),
            effort: String::new(),
            cwd: folder.clone(),
            session: None,
            prompt: String::new(),
            full_access: false,
            mcp: None,
            plugins: Vec::new(),
        };
        let events: Vec<RunEvent> = runtime.block_on(run(request, Tree::default()).collect());
        let _ = std::fs::remove_dir_all(&folder);
        assert!(
            matches!(events.as_slice(), [RunEvent::Finished { error: Some(e) }] if e.contains("`hooks`")),
            "{events:?}"
        );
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
            effort: String::new(),
            cwd: folder.clone(),
            session: Some("s1".to_owned()),
            prompt: String::new(),
            full_access: true,
            mcp: Some(attach.clone()),
            plugins: Vec::new(),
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
            plugins: Vec::new(),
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

    /// Project and local settings (repo hooks, env, permissions) must never
    /// load: the flag is there once, with only the user source.
    fn assert_user_settings_only(args: &[String]) {
        let at = args.iter().position(|a| a == "--setting-sources").unwrap();
        assert_eq!(args[at + 1], "user", "{args:?}");
        assert_eq!(args.iter().filter(|a| *a == "--setting-sources").count(), 1);
    }

    /// Every access mode, with and without Sugento's server, for one role.
    fn check_user_settings_only(role: crate::model::Role) {
        for full in [true, false] {
            for with_server in [None, Some(role.clone())] {
                assert_user_settings_only(&claude_args(with_server, full));
            }
        }
        assert_user_settings_only(&claude_args_with(Some(role), false, Some("s"), true));
    }

    #[test]
    fn a_reviewer_turn_loads_user_settings_only() {
        // Reviewer turns start with `mcp: None`.
        for full in [true, false] {
            assert_user_settings_only(&claude_args(None, full));
        }
    }

    /// The args of a Claude turn that was given these plugin folders.
    fn args_with_plugins(folders: &[PathBuf]) -> Vec<String> {
        let command = claude_command(&request_in(&std::env::temp_dir()), None, folders, None);
        let args = command.as_std().get_args();
        args.map(|a| a.to_string_lossy().into_owned()).collect()
    }

    /// A repo with one command, approved or not, and the args each role gets.
    fn args_of_role(role: Option<crate::model::Role>, approved: bool) -> Vec<String> {
        use crate::claude_files::{self, Load};
        let repo =
            scratch(&format!("plugin-{role:?}-{approved}").replace([' ', '{', '}', ':', ','], ""));
        std::fs::create_dir_all(repo.join(".claude/commands")).unwrap();
        std::fs::write(repo.join(".claude/commands/c.md"), "do it").unwrap();
        let Load::Unapproved(ask) = claude_files::check(&repo, &Default::default(), "sugplug")
        else {
            panic!("expected a question");
        };
        let repos = [crate::model::Repo {
            name: "r".to_owned(),
            path: repo.clone(),
            seed_folders: Vec::new(),
            seed_off: false,
            seed_from_workers: false,
            managed_seed: false,
            max_workers: 0,
            github: None,
            mcp_approved: None,
            claude_approved: if approved {
                ask.approvals
            } else {
                Default::default()
            },
        }];
        let turn = claude_files::for_turn(role.as_ref(), &repos);
        let out = scratch(&format!("plugin-out-{approved}-{}", turn.bundles.len()));
        let kept: Vec<_> = turn
            .bundles
            .iter()
            .map(|b| claude_files::write(&out, b).unwrap())
            .collect();
        let dirs: Vec<PathBuf> = kept.iter().map(|p| p.0.clone()).collect();
        let args = args_with_plugins(&dirs);
        let _ = std::fs::remove_dir_all(repo);
        let _ = std::fs::remove_dir_all(out);
        args
    }

    fn plugin_dirs(args: &[String]) -> usize {
        args.iter().filter(|a| *a == "--plugin-dir").count()
    }

    #[test]
    fn approved_repo_files_are_passed_to_each_role_but_never_to_a_reviewer() {
        use crate::model::Role;
        let roles = [
            Role::Chief,
            Role::Lead { repo: 0 },
            Role::Worker { repo: 0, card: 1 },
        ];
        for role in roles {
            let args = args_of_role(Some(role.clone()), true);
            assert_eq!(plugin_dirs(&args), 1, "{role:?}: {args:?}");
            // Never by turning the repo's settings back on.
            assert_user_settings_only(&args);
            // Not approved, or changed since: not passed.
            let args = args_of_role(Some(role.clone()), false);
            assert_eq!(plugin_dirs(&args), 0, "{role:?}: {args:?}");
        }
        // A reviewer turn has no role: nothing, approved or not.
        for approved in [true, false] {
            let args = args_of_role(None, approved);
            assert_eq!(plugin_dirs(&args), 0, "{args:?}");
            assert_user_settings_only(&args);
        }
    }

    #[test]
    fn approved_settings_go_in_one_private_file_and_never_widen_the_sources() {
        let file = std::env::temp_dir().join("x.settings.json");
        let mut request = request_in(&std::env::temp_dir());
        request.mcp = None;
        let command = claude_command(&request, None, &[], Some(&file));
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let at = args.iter().position(|a| a == "--settings").unwrap();
        assert_eq!(args[at + 1], file.to_string_lossy());
        assert_eq!(args.iter().filter(|a| *a == "--settings").count(), 1);
        assert_user_settings_only(&args);
        // Without it, no flag.
        assert!(!claude_args(None, true).contains(&"--settings".to_owned()));
    }

    #[test]
    fn the_review_turn_never_asks_for_repo_files() {
        let text = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/review.rs"),
        )
        .unwrap();
        let code = text.split("#[cfg(test)]").next().unwrap();
        assert!(!code.contains("claude_files"));
        assert!(code.contains("plugins: Vec::new()"));
    }

    #[test]
    fn no_plugin_flag_without_approved_files() {
        for full in [true, false] {
            assert_eq!(plugin_dirs(&claude_args(None, full)), 0);
        }
    }

    #[test]
    fn a_helper_turn_loads_user_settings_only() {
        for full in [true, false] {
            assert_user_settings_only(&claude_args(None, full));
        }
    }

    #[test]
    fn a_worker_turn_loads_user_settings_only() {
        check_user_settings_only(crate::model::Role::Worker { repo: 0, card: 1 });
    }

    #[test]
    fn a_lead_turn_loads_user_settings_only() {
        check_user_settings_only(crate::model::Role::Lead { repo: 0 });
    }

    #[test]
    fn an_orchestrator_turn_loads_user_settings_only() {
        check_user_settings_only(crate::model::Role::Chief);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sugento-notes-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn request_in(dir: &Path) -> TurnRequest {
        TurnRequest {
            provider: Provider::Claude,
            model: String::new(),
            effort: String::new(),
            cwd: dir.to_path_buf(),
            session: None,
            prompt: String::new(),
            full_access: false,
            mcp: None,
            plugins: Vec::new(),
        }
    }

    #[test]
    fn the_repo_notes_are_appended() {
        let dir = scratch("append");
        let folder = scratch("append-private");
        std::fs::write(dir.join("CLAUDE.md"), "Use tabs.").unwrap();
        let notes = write_notes(&folder, &dir).unwrap();
        let (_, command) = command_with(&request_in(&dir), Some(&notes.0), &[], None);
        let args: Vec<_> = command.as_std().get_args().collect();
        let at = args
            .iter()
            .position(|a| *a == "--append-system-prompt-file")
            .unwrap();
        let file = std::fs::read_to_string(args[at + 1]).unwrap();
        assert!(file.starts_with("Project instructions from CLAUDE.md"));
        assert!(file.contains("Use tabs."));
        // Without a file, the flag is not there (and no project settings).
        let (_, command) = command_with(&request_in(&dir), None, &[], None);
        let args: Vec<_> = command.as_std().get_args().collect();
        assert!(!args.iter().any(|a| *a == "--append-system-prompt-file"));
        assert!(args.iter().any(|a| *a == "--setting-sources"));
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn each_turn_gets_its_own_private_file_that_goes_with_the_turn() {
        let dir = scratch("private");
        let folder = scratch("private-folder");
        std::fs::write(dir.join("CLAUDE.md"), "Rules.").unwrap();
        let one = write_notes(&folder, &dir).unwrap();
        let two = write_notes(&folder, &dir).unwrap();
        assert_ne!(one.0, two.0, "a name is never reused");
        assert_eq!(one.0.parent().unwrap(), folder);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&one.0).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let path = one.0.clone();
        drop(one);
        assert!(!path.exists(), "removed when the turn ends");
        assert!(two.0.exists());
        // A file that is already there is never reused or overwritten.
        let taken = folder.join("taken.md");
        std::fs::write(&taken, "planted").unwrap();
        assert!(mcp::private::create(&taken).is_err());
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "planted");
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn leftover_files_are_cleared_at_start() {
        let folder = scratch("leftover");
        std::fs::write(folder.join("old.md"), "x").unwrap();
        // The folder is only set once per run; clearing is what is tested.
        use_notes_folder(folder.clone()).unwrap();
        assert!(!folder.join("old.md").exists());
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn the_help_check_looks_for_the_option() {
        assert!(help_names_notes_option(
            "x --append-system-prompt[-file], y"
        ));
        assert!(help_names_notes_option("--append-system-prompt-file <p>"));
        assert!(!help_names_notes_option("--append-system-prompt <prompt>"));
        assert!(!help_names_notes_option(""));
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_named_claude_md_adds_nothing_and_does_not_hang() {
        let dir = scratch("fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(dir.join("CLAUDE.md"))
            .status()
            .unwrap();
        assert!(made.success());
        assert!(repo_notes(&dir).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_repo_notes_are_cut_at_the_cap() {
        let dir = scratch("cap");
        std::fs::write(dir.join("CLAUDE.md"), "x".repeat(REPO_NOTES_CAP + 500)).unwrap();
        let notes = repo_notes(&dir).unwrap();
        assert_eq!(notes.matches('x').count(), REPO_NOTES_CAP);
        assert!(notes.contains("larger than 32 KB"));
        std::fs::write(dir.join("CLAUDE.md"), "x".repeat(REPO_NOTES_CAP)).unwrap();
        assert!(!repo_notes(&dir).unwrap().contains("larger than"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_or_unreadable_notes_file_adds_nothing() {
        let dir = scratch("missing");
        assert!(repo_notes(&dir).is_none());
        // A folder with that name cannot be read as text.
        std::fs::create_dir(dir.join("CLAUDE.md")).unwrap();
        assert!(repo_notes(&dir).is_none());
        std::fs::remove_dir(dir.join("CLAUDE.md")).unwrap();
        std::fs::write(dir.join("CLAUDE.md"), [0xff, 0xfe, 0x00]).unwrap();
        let _ = repo_notes(&dir); // odd bytes must not panic
        assert!(repo_notes(&dir.join("nope")).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nested_notes_files_are_not_read() {
        let dir = scratch("nested");
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("CLAUDE.md"), "nested").unwrap();
        assert!(repo_notes(&dir).is_none());
        assert!(repo_notes(&dir.join("sub")).unwrap().contains("nested"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_notes_link_outside_the_folder_is_ignored() {
        let outer = scratch("link");
        let dir = outer.join("repo");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(outer.join("secret.md"), "outside").unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(outer.join("secret.md"), dir.join("CLAUDE.md"));
        #[cfg(windows)]
        let linked =
            std::os::windows::fs::symlink_file(outer.join("secret.md"), dir.join("CLAUDE.md"));
        if linked.is_ok() {
            assert!(repo_notes(&dir).is_none());
            // A link that stays inside the folder is fine.
            std::fs::remove_file(dir.join("CLAUDE.md")).unwrap();
            std::fs::write(dir.join("real.md"), "inside").unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(dir.join("real.md"), dir.join("CLAUDE.md")).unwrap();
            #[cfg(windows)]
            std::os::windows::fs::symlink_file(dir.join("real.md"), dir.join("CLAUDE.md")).unwrap();
            assert!(repo_notes(&dir).unwrap().contains("inside"));
        } else {
            eprintln!("no symlink rights here: link test skipped");
        }
        let _ = std::fs::remove_dir_all(outer);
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
    fn only_a_result_with_no_turns_and_no_text_is_empty() {
        let empty = |line: &str| {
            claude_events(&[line])
                .0
                .iter()
                .any(|e| matches!(e, RunEvent::Empty))
        };
        assert!(empty(
            r#"{"type":"result","subtype":"success","is_error":false,"num_turns":0,"result":"","session_id":"s1"}"#
        ));
        assert!(empty(
            r#"{"type":"result","is_error":false,"num_turns":0,"session_id":"s1"}"#
        ));
        // A normal turn, a turn with text, an error and an older tool are not.
        assert!(!empty(
            r#"{"type":"result","is_error":false,"num_turns":1,"result":"","session_id":"s1"}"#
        ));
        assert!(!empty(
            r#"{"type":"result","is_error":false,"num_turns":0,"result":"hi","session_id":"s1"}"#
        ));
        assert!(!empty(
            r#"{"type":"result","is_error":true,"num_turns":0,"result":"","session_id":"s1"}"#
        ));
        assert!(!empty(
            r#"{"type":"result","is_error":false,"result":"","session_id":"s1"}"#
        ));
        assert!(!empty(
            r#"{"type":"system","subtype":"init","num_turns":0}"#
        ));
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
                plugins: Vec::new(),
            };
            build(&request)
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(args("high", |r| claude_command(r, None, &[], None)).contains("--effort high"));
        assert!(!args("", |r| claude_command(r, None, &[], None)).contains("--effort"));
        let setting = "-c model_reasoning_effort=\"high\"";
        assert!(args("high", codex_command).contains(setting));
        assert!(!args("", codex_command).contains("model_reasoning_effort"));
    }

    #[test]
    fn codex_picker_models_reach_exec_and_resume() {
        let offers = crate::ui::codex_specs();
        assert!(offers.contains(&"codex"));
        assert!(offers.contains(&"codex:gpt-6.3-astra"));
        for raw in offers {
            let spec = crate::model::ModelSpec::parse(&format!("{raw}@medium")).unwrap();
            assert_eq!(spec.provider, Provider::Codex);
            assert_eq!(spec.model, raw.strip_prefix("codex:").unwrap_or_default());
            for session in [None, Some("s1".to_owned())] {
                let request = TurnRequest {
                    provider: spec.provider,
                    model: spec.model.clone(),
                    effort: spec.effort.clone(),
                    session,
                    ..request_in(Path::new("."))
                };
                let command = codex_command(&request);
                let args: Vec<_> = command
                    .as_std()
                    .get_args()
                    .map(|a| a.to_str().unwrap())
                    .collect();
                let models: Vec<_> = args
                    .windows(2)
                    .filter(|pair| pair[0] == "-m")
                    .map(|pair| pair[1])
                    .collect();
                assert_eq!(
                    models,
                    raw.strip_prefix("codex:").into_iter().collect::<Vec<_>>()
                );
                assert!(
                    args.windows(2)
                        .any(|pair| pair == ["-c", "model_reasoning_effort=\"medium\""])
                );
            }
        }
    }

    /// Pins what Sugento passes to Codex on every start (#241): model, effort
    /// and sandbox are explicit, so no user default is needed for them.
    /// It does not forbid a later `--ignore-user-config` (see #241).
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
                    plugins: Vec::new(),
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
                    plugins: Vec::new(),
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
                    plugins: Vec::new(),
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
