//! The protocol of a live Codex session: `codex app-server` (issue #111).
//!
//! JSON-RPC lines on standard input and output. The chat is opened once
//! (`initialize`, then `thread/start`, or `thread/resume` with the saved
//! session id); each message is a `turn/start`, and `turn/completed` ends the
//! turn. `turn/interrupt` cuts a running turn and keeps the process. Checked
//! against codex-cli 0.178 (`codex app-server generate-json-schema`).
//!
//! Only the lines are made and read here; `session.rs` owns the process.

use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::mcp;
use crate::metrics;
use crate::runner::{self, RunEvent, TurnRequest};

/// What the app tells Codex it is.
const CLIENT: &str = "sugento";

/// The state of the protocol for one process.
#[derive(Default)]
pub(super) struct Codex {
    /// The chat, once `thread/start` or `thread/resume` answered.
    pub thread: Option<String>,
    /// The running turn, once Codex said it started. An Interrupt needs it.
    pub turn: Option<String>,
    /// A delayed turn/started can arrive after the next prompt was queued.
    previous: Option<String>,
    next_id: u64,
    /// Requests whose answer someone waits for (the opening of the chat).
    waiting: HashMap<u64, oneshot::Sender<Result<Value, String>>>,
    /// The last `turn/start`: an error answer to it ends the turn.
    starting: Option<u64>,
    /// The chat's token total, last said. Handed on at the end of a turn.
    total: Option<Value>,
}

/// What a line from Codex means for the session.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Seen {
    Nothing,
    /// The turn is working.
    Working,
    /// The turn ended.
    TurnEnd,
    /// Codex asked something; this line answers it.
    Answer(String),
}

impl Codex {
    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// A request line, with the id its answer will carry.
    fn request(&mut self, method: &str, params: Value) -> (u64, String) {
        let id = self.id();
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        (id, line)
    }

    /// The `initialize` request; its answer comes to `answer`.
    pub fn initialize(&mut self, answer: oneshot::Sender<Result<Value, String>>) -> String {
        let params = json!({"clientInfo": {"name": CLIENT, "version": env!("CARGO_PKG_VERSION")}});
        let (id, line) = self.request("initialize", params);
        self.waiting.insert(id, answer);
        line
    }

    /// The lines that open the chat: the end of the start-up, then a new
    /// chat or the saved one, with its settings (`runner::codex_live_config`).
    /// The answer (with the chat) comes to `answer`.
    pub fn open(
        &mut self,
        request: &TurnRequest,
        config: Value,
        answer: oneshot::Sender<Result<Value, String>>,
    ) -> Vec<String> {
        let initialized = json!({"method": "initialized"}).to_string();
        let mut params = json!({
            "cwd": request.cwd.to_string_lossy(),
            "approvalPolicy": "never",
            "sandbox": runner::codex_sandbox(request),
            "config": config,
        });
        if !request.model.is_empty() {
            params["model"] = json!(request.model);
        }
        let (id, line) = match &request.session {
            Some(session) => {
                params["threadId"] = json!(session);
                self.request("thread/resume", params)
            }
            None => self.request("thread/start", params),
        };
        self.waiting.insert(id, answer);
        vec![initialized, line]
    }

    /// One message, as a new turn of the open chat. `None` before the chat is
    /// open.
    pub fn turn_start(&mut self, prompt: &str) -> Option<String> {
        let thread = self.thread.clone()?;
        let input = json!([{"type": "text", "text": prompt}]);
        let (id, line) = self.request("turn/start", json!({"threadId": thread, "input": input}));
        self.starting = Some(id);
        self.turn = None;
        self.total = None;
        Some(line)
    }

    /// Cuts the running turn. `None` while Codex has not said which turn runs.
    pub fn interrupt(&mut self) -> Option<String> {
        let thread = self.thread.clone()?;
        let turn = self.turn.clone()?;
        let (_, line) = self.request(
            "turn/interrupt",
            json!({"threadId": thread, "turnId": turn}),
        );
        Some(line)
    }

    /// The process ended: nobody waits for an answer any more.
    pub fn ended(&mut self) {
        self.waiting.clear();
    }

    /// The start reply and notification can arrive in either order. Accept
    /// the first one, acknowledge delivery once and ignore the other.
    fn started(&mut self, turn: &Value, pending: &mut VecDeque<RunEvent>) -> Seen {
        let Some(id) = turn["id"].as_str().filter(|s| !s.is_empty()) else {
            return Seen::Nothing;
        };
        if self.starting.is_none() || self.previous.as_deref() == Some(id) {
            return Seen::Nothing;
        }
        self.starting = None;
        self.turn = Some(id.to_owned());
        if let Some(thread) = &self.thread {
            pending.push_back(RunEvent::Session(thread.clone()));
        }
        Seen::Working
    }

    /// Reads one line from Codex: events for the turn go to `pending`, a
    /// failure to `error`.
    pub fn read(
        &mut self,
        value: &Value,
        pending: &mut VecDeque<RunEvent>,
        error: &mut Option<String>,
    ) -> Seen {
        let method = value["method"].as_str();
        let id = value["id"].as_u64();
        // Codex asks the app something (an approval, a question for the
        // user). Nobody can answer: it is refused at once, so the turn goes
        // on instead of waiting for ever.
        if let (Some(method), Some(_)) = (method, value.get("id").filter(|id| !id.is_null())) {
            let answer = json!({
                "id": value["id"],
                "error": {"code": -32601, "message": format!("Sugento does not answer `{method}`.")},
            });
            return Seen::Answer(answer.to_string());
        }
        let Some(method) = method else {
            // An answer to one of the app's requests.
            let Some(id) = id else {
                return Seen::Nothing;
            };
            let failed = value.get("error").filter(|e| !e.is_null()).map(|e| {
                e["message"]
                    .as_str()
                    .unwrap_or("Codex refused the request.")
                    .to_owned()
            });
            if let Some(waiter) = self.waiting.remove(&id) {
                let _ = waiter.send(match failed {
                    Some(why) => Err(why),
                    None => Ok(value["result"].clone()),
                });
                return Seen::Nothing;
            }
            if self.starting == Some(id) {
                if let Some(why) = failed {
                    self.starting = None;
                    *error = Some(why);
                    return Seen::TurnEnd;
                }
                return self.started(&value["result"]["turn"], pending);
            }
            return Seen::Nothing;
        };
        let params = &value["params"];
        // An app-server can also publish events from child threads and late
        // events from the previous turn. Neither may affect this delivery.
        if let Some(thread) = params["threadId"].as_str()
            && self.thread.as_deref() != Some(thread)
        {
            return Seen::Nothing;
        }
        if method == "turn/started" {
            return self.started(&params["turn"], pending);
        }
        let Some(active) = self.turn.as_deref() else {
            return Seen::Nothing;
        };
        let turn = params["turnId"]
            .as_str()
            .or_else(|| params["turn"]["id"].as_str());
        if turn.is_some_and(|id| id != active) {
            return Seen::Nothing;
        }
        let item = &params["item"];
        let item_kind = item["type"].as_str().unwrap_or_default();
        match method {
            "item/agentMessage/delta" => {
                if let Some(delta) = params["delta"].as_str() {
                    pending.push_back(RunEvent::Delta(delta.to_owned()));
                }
                Seen::Working
            }
            "item/started" if item_kind == "commandExecution" => {
                let command = item["command"].as_str().unwrap_or_default();
                let line = format!(
                    "Running {}",
                    runner::short(runner::codex_command_text(command), 40)
                );
                pending.push_back(RunEvent::Tool(line));
                Seen::Working
            }
            "item/started" if item_kind == "mcpToolCall" && item["server"] == mcp::NAME => {
                let name = format!(
                    "mcp__{}__{}",
                    mcp::NAME,
                    item["tool"].as_str().unwrap_or("")
                );
                let line = runner::describe_tool(&name, &item["arguments"]);
                pending.push_back(RunEvent::Tool(line));
                Seen::Working
            }
            "item/completed" => {
                match item_kind {
                    "agentMessage" => {
                        if let Some(text) = item["text"].as_str().filter(|t| !t.is_empty()) {
                            pending.push_back(RunEvent::Text(text.to_owned()));
                        }
                    }
                    "fileChange" => {
                        pending.push_back(RunEvent::Tool("Editing files".to_owned()));
                    }
                    _ => {}
                }
                Seen::Working
            }
            "thread/tokenUsage/updated" => {
                self.total = Some(params["tokenUsage"]["total"].clone());
                Seen::Nothing
            }
            // Codex tries again by itself when it says so.
            "error" if params["willRetry"] != true => {
                *error = Some(failure(&params["error"]));
                Seen::Nothing
            }
            "turn/completed" if turn == Some(active) => {
                let turn = &params["turn"];
                if turn["status"] == "interrupted" && error.is_none() {
                    *error = Some("Codex interrupted the turn.".to_owned());
                }
                if turn["status"] == "failed"
                    && (error.is_none() || turn["error"]["codexErrorInfo"] == "usageLimitExceeded")
                {
                    *error = Some(failure(&turn["error"]));
                }
                // The chat's total, as `codex exec` gives it: only what is
                // new is counted.
                if let Some(tokens) = self
                    .total
                    .take()
                    .and_then(|t| metrics::codex_live_usage(&t))
                {
                    pending.push_back(RunEvent::Usage {
                        tokens,
                        running_total: true,
                    });
                }
                self.previous = self.turn.take();
                self.starting = None;
                Seen::TurnEnd
            }
            _ => Seen::Nothing,
        }
    }
}

/// Keep the reset time in the original message and surface the structured
/// limit even if the human-readable wording changes.
fn failure(error: &Value) -> String {
    let message = error["message"].as_str().unwrap_or("The turn failed.");
    if error["codexErrorInfo"] == "usageLimitExceeded" {
        format!("Usage limit: {message}")
    } else {
        message.to_owned()
    }
}

/// The chat id in the answer to `thread/start` or `thread/resume`.
pub(super) fn thread_of(answer: &Value) -> Option<String> {
    answer["thread"]["id"].as_str().map(str::to_owned)
}
