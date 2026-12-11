//! Sugento's own MCP server: agents call tools on it during a turn
//! (#124, #126). Off unless the app is started with `SUGENTO_MCP=1`.
//!
//! It listens on a loopback port and speaks the "streamable HTTP" form of
//! MCP with plain JSON replies. Each turn gets its own token, written into a
//! config file only its owner can read; the token is never in the command
//! line, the environment, the saved state or the log. Who is calling comes
//! from the token alone. Every call is checked again by the app when it is
//! carried out, so a call that waits while the user presses Stop is refused.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use iced::Task;
use iced::futures::channel::{mpsc, oneshot};
use iced::futures::{SinkExt, Stream};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::model::{AgentId, Project, Role};
use crate::roles::Caller;

mod private;

/// The name the server has in the tools' config; tools show as `mcp__sugento__*`.
pub const NAME: &str = "sugento";

const PROTOCOL: &str = "2025-06-18";
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 256 * 1024;
const MAX_LOG: u64 = 1024 * 1024;
const READ_LIMIT: Duration = Duration::from_secs(10);
/// A busy app gives an error the agent can retry, not a hang.
const ANSWER_LIMIT: Duration = Duration::from_secs(30);

/// A token. Never shown when printed for debugging.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Secret(String);

impl Secret {
    fn random() -> io::Result<Self> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        Ok(Self(bytes.iter().map(|b| format!("{b:02x}")).collect()))
    }

    /// The text with the token hidden.
    pub fn hide(&self, text: &str) -> String {
        text.replace(&self.0, "***")
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// What the tool needs to reach the server for one turn.
#[derive(Clone, Debug)]
pub struct Attach {
    /// The config file that names the server and holds the token.
    pub config: PathBuf,
    pub token: Secret,
}

/// Whose token it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owner {
    /// The project's place in the list; it cannot change while a turn runs.
    pub project: usize,
    pub agent: AgentId,
    /// The number of the turn.
    pub turn: u64,
}

type Tokens = Arc<Mutex<HashMap<Secret, Owner>>>;

fn lock(tokens: &Tokens) -> MutexGuard<'_, HashMap<Secret, Owner>> {
    tokens.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The right to call, for one turn. Dropping it revokes the token and
/// deletes its file.
pub struct Pass {
    attach: Attach,
    tokens: Tokens,
}

impl Pass {
    pub fn attach(&self) -> Attach {
        self.attach.clone()
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        // Revoked first: the file is of no use from here on.
        lock(&self.tokens).remove(&self.attach.token);
        let _ = std::fs::remove_file(&self.attach.config);
    }
}

/// The app's side of the server.
pub struct Server {
    port: u16,
    folder: PathBuf,
    tokens: Tokens,
}

impl Server {
    /// Opens the port and clears the config files a crash left behind. Serve
    /// the listener with `serve`.
    pub fn bind(folder: PathBuf) -> io::Result<(Server, TcpListener)> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&folder)?;
        for entry in std::fs::read_dir(&folder)?.flatten() {
            if entry.path().extension().is_some_and(|e| e == "json") {
                std::fs::remove_file(entry.path())?;
            }
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let server = Server {
            port: listener.local_addr()?.port(),
            folder,
            tokens: Tokens::default(),
        };
        Ok((server, listener))
    }

    /// Answers requests for as long as the stream is polled. Each tool call
    /// comes out as a `Call`, for the app to answer.
    pub fn serve(&self, listener: TcpListener) -> impl Stream<Item = Call> + Send + 'static {
        let door = Door {
            port: self.port,
            folder: self.folder.clone(),
            tokens: self.tokens.clone(),
        };
        iced::stream::channel(32, async move |calls| accept(listener, door, calls).await)
    }

    /// A new token for one turn, and its config file.
    pub fn pass(&self, owner: Owner) -> io::Result<Pass> {
        let token = Secret::random()?;
        let config = self
            .folder
            .join(format!("{}-{}.json", std::process::id(), owner.turn));
        let text = json!({"mcpServers": {NAME: {
            "type": "http",
            "url": format!("http://127.0.0.1:{}/mcp", self.port),
            "headers": {"Authorization": format!("Bearer {}", token.0)},
        }}})
        .to_string();
        let mut file = private::create(&config)?;
        // Held from here on, so a failed write leaves no file behind.
        let pass = Pass {
            attach: Attach {
                config,
                token: token.clone(),
            },
            tokens: self.tokens.clone(),
        };
        file.write_all(text.as_bytes())?;
        lock(&self.tokens).insert(token, owner);
        Ok(pass)
    }

    /// Whose token this is now; `None` once it was revoked.
    pub fn owner(&self, token: &Secret) -> Option<Owner> {
        lock(&self.tokens).get(token).copied()
    }

    fn log(&self, line: &str) {
        log(&self.folder, line);
    }
}

/// The tools of the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// Says who the caller is.
    Whoami,
}

impl Tool {
    pub const ALL: [Tool; 1] = [Tool::Whoami];

    pub fn name(self) -> &'static str {
        match self {
            Tool::Whoami => "whoami",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    /// Why this role may not call the tool. A tool that stands for an action
    /// asks `roles::may` for it.
    pub fn may(self, _role: &Role) -> Result<(), &'static str> {
        match self {
            Tool::Whoami => Ok(()),
        }
    }

    fn listing(self) -> Value {
        match self {
            Tool::Whoami => json!({
                "name": self.name(),
                "description": "Who you are in Sugento: your address, role, project, repo and task card.",
                "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            }),
        }
    }
}

/// Where the answer to a call goes.
type Reply = oneshot::Sender<Result<String, String>>;

/// One tool call, on its way to the app.
#[derive(Clone, Debug)]
pub struct Call {
    pub token: Secret,
    pub tool: Tool,
    pub arguments: Value,
    reply: Arc<Mutex<Option<Reply>>>,
}

impl Call {
    fn new(
        token: Secret,
        tool: Tool,
        arguments: Value,
    ) -> (Self, oneshot::Receiver<Result<String, String>>) {
        let (reply, answer) = oneshot::channel();
        let call = Call {
            token,
            tool,
            arguments,
            reply: Arc::new(Mutex::new(Some(reply))),
        };
        (call, answer)
    }

    /// Answers a caller that still waits.
    #[cfg(test)]
    pub fn answer(&self, result: Result<String, String>) {
        if let Some(reply) = self.take_reply() {
            let _ = reply.send(result);
        }
    }

    /// The way back, once. `None` when the caller stopped waiting: such a
    /// call must not be carried out late.
    fn take_reply(&self) -> Option<Reply> {
        let mut reply = self.reply.lock().unwrap_or_else(PoisonError::into_inner);
        reply.take().filter(|reply| !reply.is_canceled())
    }
}

/// One line per call: when, who, what, and how it went. Never the token.
fn log(folder: &Path, line: &str) {
    let path = folder.join("calls.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG) {
        let _ = std::fs::rename(&path, folder.join("calls.log.old"));
    }
    let when = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    if let Ok(mut file) = std::fs::File::options()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{when} {line}");
    }
}

#[derive(Clone)]
struct Door {
    port: u16,
    folder: PathBuf,
    tokens: Tokens,
}

async fn accept(listener: TcpListener, door: Door, calls: mpsc::Sender<Call>) {
    let listener = match tokio::net::TcpListener::from_std(listener) {
        Ok(listener) => listener,
        Err(error) => {
            log(&door.folder, &format!("server did not start: {error}"));
            return;
        }
    };
    let busy = Arc::new(());
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        // A runaway client must not pile up tasks without end.
        if Arc::strong_count(&busy) > 64 {
            continue;
        }
        let (door, calls, busy) = (door.clone(), calls.clone(), busy.clone());
        tokio::spawn(async move {
            handle(stream, &door, calls).await;
            drop(busy);
        });
    }
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

/// Reads one request. The error is the HTTP status to answer with.
async fn read(stream: &mut TcpStream) -> Result<Request, u16> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if data.len() > MAX_HEAD {
            return Err(431);
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(400),
            Ok(n) => data.extend_from_slice(&chunk[..n]),
        }
    };
    let head = std::str::from_utf8(&data[..head_end]).map_err(|_| 400u16)?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(path)) = (first.next(), first.next()) else {
        return Err(400);
    };
    let (method, path) = (method.to_owned(), path.to_owned());
    let mut headers = HashMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        let name = name.trim().to_ascii_lowercase();
        // Two of one kind could be read two ways.
        if headers.insert(name, value.trim().to_owned()).is_some() {
            return Err(400);
        }
    }
    if headers.contains_key("transfer-encoding") {
        return Err(411);
    }
    let length = match headers.get("content-length") {
        Some(text) => text.parse::<usize>().map_err(|_| 400u16)?,
        None => 0,
    };
    if length > MAX_BODY {
        return Err(413);
    }
    let mut body = data.split_off(head_end + 4);
    while body.len() < length {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(400),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(length);
    Ok(Request {
        method,
        path,
        headers,
        body,
    })
}

async fn handle(mut stream: TcpStream, door: &Door, calls: mpsc::Sender<Call>) {
    let (status, body) = match timeout(READ_LIMIT, read(&mut stream)).await {
        Ok(Ok(request)) => answer(&request, door, calls).await,
        Ok(Err(status)) => (status, None),
        Err(_) => (408, None),
    };
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        _ => "Refused",
    };
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let allow = if status == 405 { "Allow: POST\r\n" } else { "" };
    let reply = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{allow}\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Checks who is asking and answers: the HTTP status and the JSON reply.
async fn answer(request: &Request, door: &Door, calls: mpsc::Sender<Call>) -> (u16, Option<Value>) {
    let local = [
        format!("127.0.0.1:{}", door.port),
        format!("localhost:{}", door.port),
    ];
    let header = |name: &str| request.headers.get(name).map(String::as_str);
    // A web page in a browser can reach loopback; it must not get in.
    let own_host = header("host").is_some_and(|h| local.iter().any(|l| l == h));
    let own_origin = header("origin").is_none_or(|origin| {
        let host = origin.strip_prefix("http://");
        host.is_some_and(|h| local.iter().any(|l| l == h))
    });
    if !own_host || !own_origin {
        log(&door.folder, "refused: foreign host or origin");
        return (403, None);
    }
    if request.path != "/mcp" {
        return (404, None);
    }
    let token = header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(|token| Secret(token.to_owned()))
        .filter(|token| lock(&door.tokens).contains_key(token));
    let Some(token) = token else {
        log(&door.folder, "refused: no valid token");
        return (401, None);
    };
    if request.method != "POST" {
        return (405, None);
    }
    let Ok(message) = serde_json::from_slice::<Value>(&request.body) else {
        return (400, Some(failure(Value::Null, -32700, "Not valid JSON.")));
    };
    let Some(method) = message["method"].as_str() else {
        return (
            400,
            Some(failure(Value::Null, -32600, "Not a single request.")),
        );
    };
    // A notification wants no answer.
    let Some(id) = message.get("id").cloned() else {
        return (202, None);
    };
    let params = &message["params"];
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": NAME, "version": env!("CARGO_PKG_VERSION")},
        })),
        "ping" => Ok(json!({})),
        // The app checks the role again for each call.
        "tools/list" => Ok(json!({"tools": Tool::ALL.map(Tool::listing)})),
        "tools/call" => call(params, token, calls).await,
        _ => Err((-32601, "Method not found.".to_owned())),
    };
    let reply = match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, why)) => failure(id, code, &why),
    };
    (200, Some(reply))
}

fn failure(id: Value, code: i64, why: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": why}})
}

/// Hands a tool call to the app and waits for its answer.
async fn call(
    params: &Value,
    token: Secret,
    mut calls: mpsc::Sender<Call>,
) -> Result<Value, (i64, String)> {
    let name = params["name"].as_str().unwrap_or_default();
    let Some(tool) = Tool::named(name) else {
        return Err((-32602, "There is no such tool.".to_owned()));
    };
    let arguments = match &params["arguments"] {
        Value::Null => json!({}),
        other => other.clone(),
    };
    if !arguments.is_object() {
        return Ok(outcome(Err("`arguments` must be an object.".to_owned())));
    }
    let (call, answer) = Call::new(token, tool, arguments);
    let busy = || Err("Sugento is busy. Nothing was done; call again.".to_owned());
    let result = timeout(ANSWER_LIMIT, async {
        calls.send(call).await.ok()?;
        answer.await.ok()
    });
    Ok(outcome(result.await.ok().flatten().unwrap_or_else(busy)))
}

fn outcome(result: Result<String, String>) -> Value {
    let failed = result.is_err();
    let text = result.unwrap_or_else(|why| why);
    json!({"content": [{"type": "text", "text": text}], "isError": failed})
}

/// Who the caller is, as `whoami` tells it.
fn whoami(project: &Project, caller: &Caller) -> Value {
    let (role, repo, card) = match caller.role {
        Role::Chief => ("orchestrator", None, None),
        Role::Lead { repo } => ("team lead", Some(repo), None),
        Role::Worker { repo, card } => ("worker", Some(repo), Some(card)),
    };
    json!({
        "address": project.agent(caller.agent).map(|a| &a.name),
        "role": role,
        "project": project.name,
        "repo": repo.and_then(|r| project.repos.get(r)).map(|r| &r.name),
        "card": card,
    })
}

impl crate::App {
    /// Carries out a tool call and answers it.
    pub(crate) fn on_call(&mut self, call: Call) -> Task<crate::Message> {
        let Some(reply) = call.take_reply() else {
            return Task::none();
        };
        let (who, result) = self.carry_out(&call);
        if let Some(server) = &self.mcp {
            let how = match &result {
                Ok(_) => "ok".to_owned(),
                Err(why) => format!("refused: {why}"),
            };
            server.log(&format!("{who} {} {how}", call.tool.name()));
        }
        let _ = reply.send(result);
        Task::none()
    }

    /// The caller's name for the log, and the answer. Everything is checked
    /// here, when it happens, not only when the request came in.
    fn carry_out(&mut self, call: &Call) -> (String, Result<String, String>) {
        let over = || {
            let why = "This turn is over, so nothing was done.";
            ("?".to_owned(), Err(why.to_owned()))
        };
        let owner = self.mcp.as_ref().and_then(|s| s.owner(&call.token));
        let Some(owner) = owner else {
            return over();
        };
        let current = self.turns.get(&(owner.project, owner.agent));
        if current.is_none_or(|turn| turn.number != owner.turn) {
            return over();
        }
        let Some(project) = self.state.projects.get(owner.project) else {
            return over();
        };
        let Some(agent) = project.agent(owner.agent) else {
            return over();
        };
        let who = agent.name.clone();
        if agent.stopped_by_user {
            let why = "The user stopped you, so nothing was done.";
            return (who, Err(why.to_owned()));
        }
        let Some(caller) = Caller::of(owner.project, project, owner.agent) else {
            return over();
        };
        if let Err(why) = call.tool.may(&caller.role) {
            return (who, Err(why.to_owned()));
        }
        let result = match call.tool {
            Tool::Whoami => match call.arguments.as_object().and_then(|a| a.keys().next()) {
                Some(extra) => Err(format!("`whoami` takes no arguments, but got `{extra}`.")),
                None => Ok(whoami(project, &caller).to_string()),
            },
        };
        (who, result)
    }
}

#[cfg(test)]
mod tests;
