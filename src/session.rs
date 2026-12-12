//! A live Claude session: one process kept open for an agent, instead of a new
//! start for every message (issue #111, PR 5).
//!
//! Messages go in on standard input as stream-json lines; the output is read
//! all the time by a task of its own and handed to the turn that waits for it.
//! One `result` line ends a turn, and the process then waits for the next
//! message. Off by default; any error falls back to the per-turn runner.
//!
//! Stop always wins. `Live::halt` marks the session, kills the whole process
//! tree, and only then drops standard input. `Live::send` checks that mark and
//! queues the line under the same lock, so a Stop cannot land in between.
//! Automatic closes (`Live::close`) use the same kill but are not a Stop: the
//! caller never sets `stopped_by_user` for them.
//!
//! Steer: a message for a busy agent goes into the open process (`steer`).
//! Interrupt: `interrupt` ends the running turn and keeps the process; the
//! `result` the tool answers with is dropped, not shown as a turn end.
//! Idle close and the cap of live processes are decided by the app, from
//! `idle_for`.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use iced::futures::{Stream, StreamExt, stream};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::sync::mpsc;

use crate::runner::{self, LiveFiles, RunEvent, Tree, TurnRequest};

/// What the reader hands to the turn that waits.
enum Out {
    Event(RunEvent),
    /// A `result` line: the turn is over; the process stays.
    TurnEnd(Option<String>),
    /// The process ended.
    Exited(Option<String>),
}

/// Why a message was not queued.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// A Stop (or a halt of the app) came, or the user's stop still holds.
    Stopped,
    /// The agent may not start now (`resume::may_start` said no).
    NotAllowed,
    /// An earlier turn is still running.
    Busy,
    /// Nothing is running, so there is nothing to steer.
    Idle,
    /// No process, or it ended.
    Closed,
}

struct Gate {
    halted: bool,
    writer: Option<mpsc::UnboundedSender<String>>,
}

struct Shared {
    /// The mark and the way in to standard input: one lock for both.
    gate: Mutex<Gate>,
    /// The process and all it starts. Only this session's: a turn's own tree
    /// (for the fallback) is another one.
    tree: Tree,
    /// What was fixed at the start of the process.
    print: String,
    out: tokio::sync::Mutex<Option<mpsc::UnboundedReceiver<Out>>>,
    /// A turn is in flight (from `send` to its `result`).
    busy: AtomicBool,
    dead: AtomicBool,
    /// An Interrupt was sent: the next `result` and what comes before it
    /// belong to the cut turn and are dropped.
    cut: AtomicBool,
    /// When the process last did something for a turn.
    last: Mutex<Instant>,
    files: Mutex<Option<LiveFiles>>,
    /// Said once, at the start of the first turn, as on the per-turn runner.
    notice: Mutex<Option<String>>,
}

/// The handle of one agent's live session. Cheap to clone.
#[derive(Clone)]
pub struct Live(Arc<Shared>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Live {
    /// A session for turns like `request`; no process is started yet.
    pub fn new(request: &TurnRequest) -> Live {
        Live::with_print(runner::live_print(request))
    }

    fn with_print(print: String) -> Live {
        Live(Arc::new(Shared {
            gate: Mutex::new(Gate {
                halted: false,
                writer: None,
            }),
            tree: Tree::default(),
            print,
            out: tokio::sync::Mutex::new(None),
            busy: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            cut: AtomicBool::new(false),
            last: Mutex::new(Instant::now()),
            files: Mutex::new(None),
            notice: Mutex::new(None),
        }))
    }

    /// Can this turn use the process? Model, effort, access, the repo's
    /// notes and approved files are fixed when it starts. A turn with a
    /// Sugento token cannot: its token and files end with the turn, and the
    /// process would keep a dead one (that comes with #124).
    pub fn fits(&self, request: &TurnRequest) -> bool {
        request.mcp.is_none() && self.0.print == runner::live_print(request) && !self.is_over()
    }

    /// Halted, closed or ended: it cannot be used again.
    pub fn is_over(&self) -> bool {
        self.0.dead.load(Ordering::SeqCst) || lock(&self.0.gate).halted
    }

    /// The process and all it started, for the heartbeat's CPU reading.
    pub fn tree(&self) -> Tree {
        self.0.tree.clone()
    }

    /// How long the process has had no turn, or `None` while one runs.
    pub fn idle_for(&self) -> Option<Duration> {
        if self.0.busy.load(Ordering::SeqCst) || self.0.cut.load(Ordering::SeqCst) {
            return None;
        }
        Some(lock(&self.0.last).elapsed())
    }

    /// For tests: the process looks as if its last turn was `ago` ago.
    #[cfg(test)]
    pub(crate) fn pretend_idle(&self, ago: Duration) {
        *lock(&self.0.last) = Instant::now().checked_sub(ago).unwrap_or_else(Instant::now);
    }

    fn touch(&self) {
        *lock(&self.0.last) = Instant::now();
    }

    /// Puts a message into the turn that is running. Same checks as `send`,
    /// under the same lock. The turn's one `result` still ends it.
    pub fn steer(&self, prompt: &str, allowed: bool) -> Result<(), Refused> {
        let gate = lock(&self.0.gate);
        if gate.halted {
            return Err(Refused::Stopped);
        }
        if !allowed {
            return Err(Refused::NotAllowed);
        }
        let Some(writer) = gate.writer.as_ref() else {
            return Err(Refused::Closed);
        };
        if self.0.dead.load(Ordering::SeqCst) {
            return Err(Refused::Closed);
        }
        if !self.0.busy.load(Ordering::SeqCst) || self.0.cut.load(Ordering::SeqCst) {
            return Err(Refused::Idle);
        }
        writer
            .send(user_line(prompt))
            .map_err(|_| Refused::Closed)?;
        self.touch();
        Ok(())
    }

    /// Ends the running turn and keeps the process. False when there is no
    /// turn to end (the caller then stops it the usual way).
    pub fn interrupt(&self) -> bool {
        let gate = lock(&self.0.gate);
        let Some(writer) = gate.writer.as_ref() else {
            return false;
        };
        if gate.halted
            || self.0.dead.load(Ordering::SeqCst)
            || !self.0.busy.load(Ordering::SeqCst)
            || self.0.cut.load(Ordering::SeqCst)
        {
            return false;
        }
        let line = serde_json::json!({
            "type": "control_request",
            "request_id": "sugento-interrupt",
            "request": {"subtype": "interrupt"},
        })
        .to_string();
        if writer.send(line).is_err() {
            return false;
        }
        self.0.cut.store(true, Ordering::SeqCst);
        self.0.busy.store(false, Ordering::SeqCst);
        self.touch();
        true
    }

    /// The Stop of a session. The caller has already marked the agent as
    /// stopped by the user, if the user caused it. Order: mark, kill the
    /// whole tree, then drop standard input.
    pub fn halt(&self) {
        let writer = {
            let mut gate = lock(&self.0.gate);
            gate.halted = true;
            gate.writer.take()
        };
        self.0.tree.kill();
        drop(writer);
    }

    /// An automatic close (a changed setting, a failed turn): the same kill,
    /// and the next message resumes. Never a Stop: the caller sets no mark.
    pub fn close(&self) {
        self.halt();
    }

    /// Starts the process if there is none yet.
    pub async fn ready(&self, request: &TurnRequest) -> Result<(), String> {
        {
            let gate = lock(&self.0.gate);
            if gate.halted {
                return Err("stopped".to_owned());
            }
            if gate.writer.is_some() {
                return if self.0.dead.load(Ordering::SeqCst) {
                    Err("ended".to_owned())
                } else {
                    Ok(())
                };
            }
        }
        let (mut command, files) = runner::live_command(request).await;
        // Killed while this ran: the spawn then refuses.
        let child = self
            .0
            .tree
            .spawn(&mut command)
            .map_err(|error| format!("Could not start `claude`: {error}"))?;
        self.attach(child, Some(files))
    }

    /// Takes over a started process: its three pipes and its life.
    fn attach(&self, mut child: Child, files: Option<LiveFiles>) -> Result<(), String> {
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.start_kill();
            return Err("`claude` gave no stream".to_owned());
        };
        let stderr = child.stderr.take().map(|mut stream| {
            tokio::spawn(async move {
                let mut text = String::new();
                let _ = stream.read_to_string(&mut text).await;
                text
            })
        });
        let (line_tx, line_rx) = mpsc::unbounded_channel::<String>();
        let (out_tx, out_rx) = mpsc::unbounded_channel::<Out>();
        {
            let mut gate = lock(&self.0.gate);
            if gate.halted {
                // A Stop came while it started: it ends here.
                drop(gate);
                self.0.tree.kill();
                return Err("stopped".to_owned());
            }
            gate.writer = Some(line_tx);
        }
        *lock(&self.0.files) = files;
        *lock(&self.0.notice) = lock(&self.0.files).as_mut().and_then(|f| f.notice.take());
        *self.0.out.try_lock().map_err(|_| "busy".to_owned())? = Some(out_rx);
        tokio::spawn(write(self.0.clone(), stdin, line_rx));
        tokio::spawn(read(self.0.clone(), child, stdout, stderr, out_tx));
        Ok(())
    }

    /// Queues one message. The check and the queueing are under one lock, so
    /// a Stop cannot come between them. `allowed` is `resume::may_start`.
    pub fn send(&self, prompt: &str, allowed: bool) -> Result<(), Refused> {
        let gate = lock(&self.0.gate);
        if gate.halted {
            return Err(Refused::Stopped);
        }
        if !allowed {
            return Err(Refused::NotAllowed);
        }
        let Some(writer) = gate.writer.as_ref() else {
            return Err(Refused::Closed);
        };
        if self.0.dead.load(Ordering::SeqCst) {
            return Err(Refused::Closed);
        }
        if self.0.busy.load(Ordering::SeqCst) {
            return Err(Refused::Busy);
        }
        // Output nobody asked for (a background command finished) is old
        // news for this turn: it must not end it early.
        let Ok(mut out) = self.0.out.try_lock() else {
            return Err(Refused::Busy);
        };
        if let Some(out) = out.as_mut() {
            while out.try_recv().is_ok() {}
        }
        self.0.busy.store(true, Ordering::SeqCst);
        if writer.send(user_line(prompt)).is_err() {
            self.0.busy.store(false, Ordering::SeqCst);
            return Err(Refused::Closed);
        }
        self.touch();
        Ok(())
    }

    /// The events of the turn that `send` queued, ending with `Finished`.
    pub fn events(&self) -> impl Stream<Item = RunEvent> + Send + 'static {
        stream::unfold(Some(self.clone()), |live| async move {
            let live = live?;
            let next = {
                let mut out = live.0.out.lock().await;
                match out.as_mut() {
                    Some(out) => out.recv().await,
                    None => None,
                }
            };
            match next {
                Some(Out::Event(event)) => Some((event, Some(live))),
                Some(Out::TurnEnd(error)) => Some((RunEvent::Finished { error }, None)),
                Some(Out::Exited(error)) => {
                    let error = error.or(Some("The agent's tool stopped.".to_owned()));
                    Some((RunEvent::Finished { error }, None))
                }
                None => Some((
                    RunEvent::Finished {
                        error: Some("The agent's tool stopped.".to_owned()),
                    },
                    None,
                )),
            }
        })
    }
}

fn user_line(prompt: &str) -> String {
    serde_json::json!({
        "type": "user",
        "message": {"role": "user", "content": prompt},
    })
    .to_string()
}

/// The text of a turn that was not started because the agent may not start.
pub const NOT_STARTED: &str = "Not started: the agent may not start now.";

/// One turn through the live session. Any failure to use it (no process, a
/// Stop, a busy one) closes it and runs the turn on the per-turn runner
/// instead, in `fallback_tree`.
pub fn turn(
    live: Live,
    request: TurnRequest,
    allowed: bool,
    fallback_tree: Tree,
    earlier: Vec<Tree>,
) -> impl Stream<Item = RunEvent> + Send + 'static {
    stream::once(async move {
        // A killed process of this agent is gone before the next one starts
        // on the same chat session.
        runner::tree::ended(earlier).await;
        // Nothing is started for an agent that may not start now.
        if !allowed {
            let none: Pin<Box<dyn Stream<Item = RunEvent> + Send>> =
                Box::pin(stream::once(async {
                    RunEvent::Finished {
                        error: Some(NOT_STARTED.to_owned()),
                    }
                }));
            return none;
        }
        let sent = match live.ready(&request).await {
            Ok(()) => live.send(&request.prompt, allowed),
            Err(_) => Err(Refused::Closed),
        };
        let boxed: Pin<Box<dyn Stream<Item = RunEvent> + Send>> = match sent {
            Ok(()) => {
                let notice = lock(&live.0.notice).take();
                Box::pin(stream::iter(notice.map(RunEvent::Tool)).chain(live.events()))
            }
            // A Stop wins: nothing else is started.
            Err(Refused::Stopped) => Box::pin(stream::once(async {
                RunEvent::Finished {
                    error: Some("Stopped.".to_owned()),
                }
            })),
            Err(Refused::NotAllowed) => Box::pin(stream::once(async {
                RunEvent::Finished {
                    error: Some(NOT_STARTED.to_owned()),
                }
            })),
            Err(_) => {
                live.close();
                Box::pin(runner::run(request, fallback_tree))
            }
        };
        boxed
    })
    .flatten()
}

/// Writes the queued lines. Nothing is written after a halt.
async fn write(
    shared: Arc<Shared>,
    mut stdin: tokio::process::ChildStdin,
    mut lines: mpsc::UnboundedReceiver<String>,
) {
    while let Some(line) = lines.recv().await {
        if lock(&shared.gate).halted {
            break;
        }
        let ok = stdin.write_all(line.as_bytes()).await.is_ok()
            && stdin.write_all(b"\n").await.is_ok()
            && stdin.flush().await.is_ok();
        if !ok {
            break;
        }
    }
}

/// Reads the output for the life of the process.
async fn read(
    shared: Arc<Shared>,
    mut child: Child,
    stdout: tokio::process::ChildStdout,
    stderr: Option<tokio::task::JoinHandle<String>>,
    out: mpsc::UnboundedSender<Out>,
) {
    let mut lines = BufReader::new(stdout).lines();
    let mut pending = VecDeque::new();
    let mut error = None;
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        runner::read_claude(&line, &value, &mut pending, &mut error);
        // A cut turn: what it still says is dropped, up to its `result`.
        if shared.cut.load(Ordering::SeqCst) {
            pending.clear();
            if value["type"] == "result" {
                error = None;
                shared.cut.store(false, Ordering::SeqCst);
            }
            continue;
        }
        if matches!(value["type"].as_str(), Some("assistant" | "stream_event")) {
            shared.busy.store(true, Ordering::SeqCst);
        }
        for event in pending.drain(..) {
            let _ = out.send(Out::Event(event));
        }
        if value["type"] == "result" {
            shared.busy.store(false, Ordering::SeqCst);
            *lock(&shared.last) = Instant::now();
            let _ = out.send(Out::TurnEnd(error.take()));
        }
    }
    shared.dead.store(true, Ordering::SeqCst);
    shared.busy.store(false, Ordering::SeqCst);
    let status = child.wait().await;
    let stderr = match stderr {
        Some(handle) => handle.await.unwrap_or_default(),
        None => String::new(),
    };
    shared.tree.release();
    let failed = !status.as_ref().is_ok_and(|s| s.success());
    let error = error.or_else(|| {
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
    let _ = out.send(Out::Exited(error));
}

#[cfg(test)]
pub(crate) mod tests;
