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
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use iced::futures::{Stream, StreamExt, stream};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::sync::mpsc;

use crate::runner::{self, LiveFiles, RunEvent, Tree, TurnRequest};

/// How long an Interrupt waits for the `result` of the cut turn. The real tool
/// answers within a second; after this the process is closed.
const CUT_WAIT: Duration = Duration::from_secs(10);

/// How long a `result` held back for a steered message waits for more output
/// before the turn ends anyway.
const STEER_WAIT: Duration = Duration::from_secs(5);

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
    /// Counts the Interrupts, for their request ids and the time limit.
    interrupts: AtomicU64,
    /// How long an Interrupt may wait for its `result` before the process is
    /// closed.
    cut_wait: Mutex<Duration>,
    /// Steered messages the process has not taken yet (its echo has not come).
    /// While there is one, a `result` is not the end of the turn.
    steers: Mutex<Vec<String>>,
    /// Steers whose turn ended without their echo, for `take_steers`.
    returned: Mutex<Vec<String>>,
    /// The same, until their late echo comes (or the process ends).
    late: Mutex<Vec<String>>,
    /// Turns that run for a late steer: nobody waits for them.
    strays: AtomicUsize,
    /// How long a held `result` waits for the echo of a steer.
    steer_wait: Mutex<Duration>,
    /// When the process last did something for a turn.
    last: Mutex<Instant>,
    files: Mutex<Option<LiveFiles>>,
    /// Said once, at the start of the first turn, as on the per-turn runner.
    notice: Mutex<Option<String>>,
    /// The Sugento token and its files, for the life of the process. Bound
    /// to a turn only while one runs; revoked when the process ends.
    pass: Mutex<Option<crate::mcp::Pass>>,
    /// Whether the process said Sugento's server connected (its start-up line).
    tools: Mutex<Option<bool>>,
    /// Hidden wherever the process's output shows it.
    secret: Mutex<Option<crate::mcp::Secret>>,
    /// The role of the last bound turn. The tool list is fixed at start, so a
    /// turn with another role cannot use this process.
    role: Mutex<Option<crate::model::Role>>,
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
            interrupts: AtomicU64::new(0),
            cut_wait: Mutex::new(CUT_WAIT),
            steers: Mutex::new(Vec::new()),
            returned: Mutex::new(Vec::new()),
            late: Mutex::new(Vec::new()),
            strays: AtomicUsize::new(0),
            steer_wait: Mutex::new(STEER_WAIT),
            last: Mutex::new(Instant::now()),
            files: Mutex::new(None),
            notice: Mutex::new(None),
            pass: Mutex::new(None),
            tools: Mutex::new(None),
            secret: Mutex::new(None),
            role: Mutex::new(None),
        }))
    }

    /// Can this turn use the process? Model, effort, access, the repo's
    /// notes, approved files and project servers are fixed when it starts.
    /// The Sugento token is the process's own and is bound to each turn.
    pub fn fits(&self, request: &TurnRequest) -> bool {
        self.0.print == runner::live_print(request) && !self.is_over()
    }

    /// A Stop (or halt) came.
    fn is_halted(&self) -> bool {
        lock(&self.0.gate).halted
    }

    /// Halted, closed or ended: it cannot be used again.
    pub fn is_over(&self) -> bool {
        self.0.dead.load(Ordering::SeqCst) || lock(&self.0.gate).halted
    }

    /// Hands the process the token (and its files) it will start with. The
    /// request that starts it must carry this pass's `attach`.
    pub fn adopt(&self, pass: crate::mcp::Pass) {
        *lock(&self.0.secret) = Some(pass.attach().token);
        *lock(&self.0.pass) = Some(pass);
    }

    /// Took the pass back, for a turn that runs on the per-turn runner.
    fn take_pass(&self) -> Option<crate::mcp::Pass> {
        lock(&self.0.pass).take()
    }

    /// The token cannot be used until the next turn is bound.
    fn unbind(&self) {
        if let Some(pass) = lock(&self.0.pass).as_ref() {
            pass.unbind();
        }
    }

    /// Did the process say Sugento's server connected? `None`: not said yet.
    pub fn connected(&self) -> Option<bool> {
        *lock(&self.0.tools)
    }

    /// The process and all it started, for the heartbeat's CPU reading.
    pub fn tree(&self) -> Tree {
        self.0.tree.clone()
    }

    /// How long the process has had no turn, or `None` while one runs.
    pub fn idle_for(&self) -> Option<Duration> {
        // A process that ended or was closed has nothing running, whatever
        // state the turn was left in.
        if !self.is_over()
            && (self.0.busy.load(Ordering::SeqCst)
                || self.0.cut.load(Ordering::SeqCst)
                || self.0.strays.load(Ordering::SeqCst) > 0)
        {
            return None;
        }
        Some(lock(&self.0.last).elapsed())
    }

    /// For tests: the process looks as if its last turn was `ago` ago.
    #[cfg(test)]
    pub(crate) fn pretend_idle(&self, ago: Duration) {
        *lock(&self.0.last) = Instant::now().checked_sub(ago).unwrap_or_else(Instant::now);
    }

    /// For tests: a shorter wait for the `result` of an Interrupt.
    #[cfg(test)]
    pub(crate) fn set_cut_wait(&self, wait: Duration) {
        *lock(&self.0.cut_wait) = wait;
    }

    /// Steered messages the process never took (it ended first). The caller
    /// sends them as a normal message; they are handed out once.
    pub fn take_steers(&self) -> Vec<String> {
        let mut all = std::mem::take(&mut *lock(&self.0.returned));
        all.append(&mut lock(&self.0.steers));
        all
    }

    /// For tests: a shorter wait for the echo of a steer.
    #[cfg(test)]
    pub(crate) fn set_steer_wait(&self, wait: Duration) {
        *lock(&self.0.steer_wait) = wait;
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
        // Kept until the process echoes it: if it ends first, the caller
        // gets it back from `take_steers`.
        lock(&self.0.steers).push(prompt.to_owned());
        if writer.send(user_line(prompt)).is_err() {
            lock(&self.0.steers).pop();
            return Err(Refused::Closed);
        }
        self.touch();
        Ok(())
    }

    /// Ends the running turn and keeps the process. False when there is no
    /// turn to end, or a steered message is still waiting in the process (it
    /// would run as a turn of its own after the cut): the caller then stops
    /// the process the usual way. If the `result` of the cut turn does not
    /// come in time, the process is closed.
    pub fn interrupt(&self) -> bool {
        let gate = lock(&self.0.gate);
        let Some(writer) = gate.writer.as_ref() else {
            return false;
        };
        if gate.halted
            || self.0.dead.load(Ordering::SeqCst)
            || !self.0.busy.load(Ordering::SeqCst)
            || self.0.cut.load(Ordering::SeqCst)
            || !lock(&self.0.steers).is_empty()
        {
            return false;
        }
        let number = self.0.interrupts.fetch_add(1, Ordering::SeqCst) + 1;
        let line = serde_json::json!({
            "type": "control_request",
            "request_id": format!("sugento-interrupt-{number}"),
            "request": {"subtype": "interrupt"},
        })
        .to_string();
        // Before the line goes: a quick answer must find the mark set.
        self.0.cut.store(true, Ordering::SeqCst);
        self.0.busy.store(false, Ordering::SeqCst);
        if writer.send(line).is_err() {
            self.0.cut.store(false, Ordering::SeqCst);
            self.0.busy.store(true, Ordering::SeqCst);
            return false;
        }
        // The turn is over: no call with the token until the next one is bound.
        self.unbind();
        self.touch();
        drop(gate);
        let wait = *lock(&self.0.cut_wait);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let live = self.clone();
            runtime.spawn(async move {
                tokio::time::sleep(wait).await;
                if live.0.interrupts.load(Ordering::SeqCst) == number
                    && live.0.cut.load(Ordering::SeqCst)
                {
                    // No answer: the process is closed, and the next message
                    // starts a new one that resumes the chat.
                    live.close();
                }
            });
        }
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
        // Revoked first: no tool call passes from here on.
        drop(self.take_pass());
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
    pub fn send(
        &self,
        prompt: &str,
        allowed: bool,
        bind: Option<(crate::mcp::Owner, crate::model::Role)>,
    ) -> Result<(), Refused> {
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
        // The token works for this turn from here, under the same lock as
        // the queueing: a Stop cannot land between the two.
        if let Some((owner, role)) = bind {
            let mut last = lock(&self.0.role);
            if last.as_ref().is_some_and(|last| *last != role) {
                // Its tool list was made for the other role.
                return Err(Refused::Closed);
            }
            *last = Some(role.clone());
            drop(last);
            match lock(&self.0.pass).as_ref() {
                Some(pass) => pass.bind(owner, role),
                None => return Err(Refused::Closed),
            }
        }
        self.0.busy.store(true, Ordering::SeqCst);
        if writer.send(user_line(prompt)).is_err() {
            self.0.busy.store(false, Ordering::SeqCst);
            self.unbind();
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
    bind: Option<(crate::mcp::Owner, crate::model::Role)>,
    fallback_tree: Tree,
    earlier: Vec<Tree>,
) -> impl Stream<Item = RunEvent> + Send + 'static {
    turn_with(
        live,
        request,
        allowed,
        bind,
        fallback_tree,
        earlier,
        |r, t| Box::pin(runner::run(r, t)),
    )
}

type Events = Pin<Box<dyn Stream<Item = RunEvent> + Send>>;

/// `turn`, with the per-turn runner given (tests give one that is not Claude).
fn turn_with(
    live: Live,
    request: TurnRequest,
    allowed: bool,
    bind: Option<(crate::mcp::Owner, crate::model::Role)>,
    fallback_tree: Tree,
    earlier: Vec<Tree>,
    run: impl FnOnce(TurnRequest, Tree) -> Events + Send + 'static,
) -> impl Stream<Item = RunEvent> + Send + 'static {
    stream::once(async move {
        // A killed process of this agent is gone before the next one starts
        // on the same chat session.
        runner::tree::ended(earlier).await;
        // Nothing is started for an agent that may not start now.
        if !allowed {
            live.unbind();
            let none: Pin<Box<dyn Stream<Item = RunEvent> + Send>> =
                Box::pin(stream::once(async {
                    RunEvent::Finished {
                        error: Some(NOT_STARTED.to_owned()),
                    }
                }));
            return none;
        }
        let sent = match live.ready(&request).await {
            Ok(()) => live.send(&request.prompt, allowed, bind.clone()),
            // A Stop during the start is a Stop: nothing else starts.
            Err(_) if live.is_halted() => Err(Refused::Stopped),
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
                // The usual runner takes the process's token with it, so the
                // turn has the same tools; it is revoked when the turn ends or
                // is stopped (the stream is dropped).
                let pass = live.take_pass();
                live.close();
                let mut request = request;
                if let (Some(pass), Some((owner, role))) = (&pass, bind) {
                    pass.bind(owner, role);
                    request.mcp = Some(pass.attach());
                }
                // The killed process is gone before the usual runner starts on
                // the same chat session.
                let killed = live.tree();
                let inner: Events = Box::pin(runner::tree::after(vec![killed], move || {
                    run(request, fallback_tree)
                }));
                Box::pin(stream::unfold(
                    (inner, pass),
                    |(mut inner, pass)| async move {
                        let event = inner.next().await?;
                        Some((event, (inner, pass)))
                    },
                ))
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

/// The `result` of a turn: no call with the token until the next turn, and
/// the turn's waiter is told.
/// Decided under the gate, so a steer cannot slip in between. False (and
/// nothing done) when a steer is not echoed yet and `force` is not set.
fn end_turn(
    shared: &Shared,
    out: &mpsc::UnboundedSender<Out>,
    error: &mut Option<String>,
    force: bool,
) -> bool {
    let gate = lock(&shared.gate);
    if !force && !lock(&shared.steers).is_empty() {
        return false;
    }
    if let Some(pass) = lock(&shared.pass).as_ref() {
        pass.unbind();
    }
    shared.busy.store(false, Ordering::SeqCst);
    *lock(&shared.last) = Instant::now();
    drop(gate);
    let _ = out.send(Out::TurnEnd(error.take()));
    true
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
    // A `result` was held back for a steered message that is not echoed yet.
    let mut held = false;
    loop {
        let next = if held {
            let wait = *lock(&shared.steer_wait);
            tokio::time::timeout(wait, lines.next_line()).await
        } else {
            Ok(lines.next_line().await)
        };
        let mut line = match next {
            Ok(Ok(Some(line))) => line,
            Ok(_) => break,
            Err(_) => {
                // Nothing more came: the echo is not coming. The turn ends,
                // and the untaken steers go back as normal messages.
                held = false;
                let mut steers = lock(&shared.steers);
                lock(&shared.late).extend(steers.iter().cloned());
                lock(&shared.returned).append(&mut steers);
                drop(steers);
                end_turn(&shared, &out, &mut error, true);
                continue;
            }
        };
        if let Some(secret) = lock(&shared.secret).as_ref() {
            line = secret.hide(&line);
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        runner::read_claude(&line, &value, &mut pending, &mut error);
        // The process took a steered message: its echo.
        if value["type"] == "user"
            && value["isReplay"] == true
            && let Some(text) = value["message"]["content"].as_str()
        {
            let mut steers = lock(&shared.steers);
            if let Some(at) = steers.iter().position(|s| s == text) {
                steers.remove(at);
                // Taken: the turn goes on, and no limit runs while it answers.
                if steers.is_empty() {
                    held = false;
                }
            } else {
                // Too late: its turn was ended without it. What it now does
                // is a turn nobody waits for, dropped up to its `result`.
                let mut late = lock(&shared.late);
                if let Some(at) = late.iter().position(|s| s == text) {
                    late.remove(at);
                    shared.strays.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        // A cut turn: what it still says is dropped, up to its `result`.
        if shared.cut.load(Ordering::SeqCst) {
            pending.clear();
            if value["type"] == "result" {
                error = None;
                shared.cut.store(false, Ordering::SeqCst);
            }
            continue;
        }
        // A turn that nobody waits for (a late steer): dropped up to its `result`.
        if shared.strays.load(Ordering::SeqCst) > 0 {
            pending.clear();
            if value["type"] == "result" {
                error = None;
                shared.strays.fetch_sub(1, Ordering::SeqCst);
            }
            continue;
        }
        if matches!(value["type"].as_str(), Some("assistant" | "stream_event")) {
            shared.busy.store(true, Ordering::SeqCst);
        }
        for event in pending.drain(..) {
            if let RunEvent::Tools(connected) = &event {
                *lock(&shared.tools) = Some(*connected);
            }
            let _ = out.send(Out::Event(event));
        }
        if value["type"] == "result" {
            // Decided under the gate, so a steer cannot slip in between: while
            // a steered message is not taken yet, its answer is another
            // `result`, and this one is not the end of the turn.
            held = !end_turn(&shared, &out, &mut error, false);
        }
    }
    shared.dead.store(true, Ordering::SeqCst);
    shared.busy.store(false, Ordering::SeqCst);
    // The process ended: its token and files go with it.
    drop(lock(&shared.pass).take());
    let status = child.wait().await;
    let stderr = match stderr {
        Some(handle) => handle.await.unwrap_or_default(),
        None => String::new(),
    };
    shared.tree.release();
    let stderr = match lock(&shared.secret).as_ref() {
        Some(secret) => secret.hide(&stderr),
        None => stderr,
    };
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
