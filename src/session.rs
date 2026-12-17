//! A live session: one process kept open for an agent, instead of a new
//! start for every message (issue #111). Claude Code takes stream-json lines;
//! Codex runs as `codex app-server` and takes JSON-RPC lines (`codex.rs`).
//! Gemini has no such mode that was tried: it stays on the per-turn runner.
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
//! Interrupt: `interrupt` ends the running turn and keeps the process; the
//! `result` the tool answers with is dropped, not shown as a turn end.
//! Idle close and the cap of live processes are decided by the app, from
//! `idle_for`.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use iced::futures::{Stream, StreamExt, stream};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::sync::{mpsc, oneshot};

use crate::model::Provider;
use crate::runner::{self, LiveFiles, RunEvent, Tree, TurnRequest};

mod codex;

/// How long a new Codex process may take to open the chat. It took well under
/// a second here; a slow start falls back to the per-turn runner.
const OPEN_WAIT: Duration = Duration::from_secs(60);

/// How long an Interrupt waits for the `result` of the cut turn. The real tool
/// answers within a second; after this the process is closed.
const CUT_WAIT: Duration = Duration::from_secs(10);

/// Makes a token for one turn of the per-turn runner.
pub type Fresh = Box<dyn FnOnce() -> Option<crate::mcp::Pass> + Send>;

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
    /// No process, or it ended.
    Closed,
}

struct Gate {
    halted: bool,
    writer: Option<mpsc::UnboundedSender<String>>,
}

struct Shared {
    /// The tool of the process: its lines are Claude's or Codex's.
    provider: Provider,
    /// The state of Codex's protocol (unused for Claude). Taken after `gate`
    /// when both are needed, never before it.
    codex: Mutex<codex::Codex>,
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
    /// The process was closed because an Interrupt got no `result` in time.
    timed_out: AtomicBool,
    /// How long an Interrupt may wait for its `result` before the process is
    /// closed.
    cut_wait: Mutex<Duration>,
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
    /// Makes a new token for a turn that has to run on the per-turn runner
    /// (the process was closed and took its token with it). Set by the app
    /// for each turn; used once.
    fresh: Mutex<Option<(Fresh, String)>>,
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
        Live::with_print(runner::live_print(request), request.provider)
    }

    fn with_print(print: String, provider: Provider) -> Live {
        Live(Arc::new(Shared {
            provider,
            codex: Mutex::new(codex::Codex::default()),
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
            timed_out: AtomicBool::new(false),
            cut_wait: Mutex::new(CUT_WAIT),
            last: Mutex::new(Instant::now()),
            files: Mutex::new(None),
            notice: Mutex::new(None),
            pass: Mutex::new(None),
            tools: Mutex::new(None),
            secret: Mutex::new(None),
            role: Mutex::new(None),
            fresh: Mutex::new(None),
        }))
    }

    /// Can this turn use the process? Model, effort, access, the repo's
    /// notes, approved files and project servers are fixed when it starts.
    /// The Sugento token is the process's own and is bound to each turn.
    pub fn fits(&self, request: &TurnRequest) -> bool {
        if self.is_over() || self.0.print != runner::live_print(request) {
            return false;
        }
        // General and each card can use the same agent with different chats.
        self.0.provider != Provider::Codex
            || lock(&self.0.codex)
                .thread
                .as_ref()
                .is_none_or(|open| request.session.as_ref() == Some(open))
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
        if self.0.provider == Provider::Codex {
            // Codex connects during thread/start, before send binds the turn.
            pass.unbind();
        }
        *lock(&self.0.secret) = Some(pass.attach().token);
        *lock(&self.0.pass) = Some(pass);
    }

    /// What to call for a new token if this turn falls back to the per-turn
    /// runner, and the prompt to use if a token cannot be made.
    pub fn set_fresh(&self, fresh: Fresh, block: String) {
        *lock(&self.0.fresh) = Some((fresh, block));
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
        if self.0.provider == Provider::Codex {
            return lock(&self.0.pass).as_ref().map(crate::mcp::Pass::listed);
        }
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
            && (self.0.busy.load(Ordering::SeqCst) || self.0.cut.load(Ordering::SeqCst))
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

    /// For tests: an Interrupt was sent to this process.
    #[cfg(test)]
    pub(crate) fn was_cut(&self) -> bool {
        self.0.interrupts.load(Ordering::SeqCst) > 0
    }

    /// Waits until the cut turn's `result` has come (or the process was
    /// closed for want of it). True when the process can take the next message.
    pub(crate) async fn settled(&self) -> bool {
        while self.0.cut.load(Ordering::SeqCst) && !self.is_over() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        !self.0.timed_out.load(Ordering::SeqCst)
    }

    /// The process was closed because an Interrupt got no `result` in time.
    pub fn timed_out(&self) -> bool {
        self.0.timed_out.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn mark_timed_out_for_test(&self) {
        self.0.timed_out.store(true, Ordering::SeqCst);
        self.close();
    }

    /// For tests: a shorter wait for the `result` of an Interrupt.
    #[cfg(test)]
    pub(crate) fn set_cut_wait(&self, wait: Duration) {
        *lock(&self.0.cut_wait) = wait;
    }

    fn touch(&self) {
        *lock(&self.0.last) = Instant::now();
    }

    /// Ends the running turn and keeps the process. False when there is no
    /// turn to end (the caller then stops the process the usual way). If the `result` of the cut turn does not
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
        {
            return false;
        }
        let number = self.0.interrupts.load(Ordering::SeqCst) + 1;
        let line = match self.0.provider {
            // Codex has not said yet which turn runs: nothing to cut by name.
            Provider::Codex => match lock(&self.0.codex).interrupt() {
                Some(line) => line,
                None => return false,
            },
            _ => serde_json::json!({
                "type": "control_request",
                "request_id": format!("sugento-interrupt-{number}"),
                "request": {"subtype": "interrupt"},
            })
            .to_string(),
        };
        self.0.interrupts.store(number, Ordering::SeqCst);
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
                    live.0.timed_out.store(true, Ordering::SeqCst);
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
            if self.0.dead.load(Ordering::SeqCst) {
                return Err("ended".to_owned());
            }
            if gate.writer.is_some() {
                return Ok(());
            }
        }
        // Codex's settings go with the opening of the chat, on standard input.
        let config = match self.0.provider {
            Provider::Codex => Some(runner::codex_live_config(request).await?),
            _ => None,
        };
        let (program, mut command, files) = match self.0.provider {
            Provider::Codex => ("codex", runner::codex_live_command(request), None),
            _ => {
                let (command, files) = runner::live_command(request).await;
                ("claude", command, Some(files))
            }
        };
        // Killed while this ran: the spawn then refuses.
        let child = self
            .0
            .tree
            .spawn(&mut command)
            .map_err(|error| format!("Could not start `{program}`: {error}"))?;
        self.attach(child, files)?;
        if let Some(config) = config {
            self.open_chat(request, config).await?;
        }
        Ok(())
    }

    /// Codex: the start-up talk and the opening of the chat (the saved one
    /// when the request has a session). A turn can be sent only after it.
    async fn open_chat(&self, request: &TurnRequest, config: Value) -> Result<(), String> {
        let rx = self.ask(|codex, tx| vec![codex.initialize(tx)]);
        answer(rx).await?;
        let rx = self.ask(|codex, tx| codex.open(request, config, tx));
        let opened = answer(rx).await?;
        let thread = codex::thread_of(&opened)
            .ok_or_else(|| "`codex app-server` opened no chat".to_owned())?;
        if request.session.as_ref().is_some_and(|id| *id != thread) {
            return Err("Codex did not resume the requested chat".to_owned());
        }
        lock(&self.0.codex).thread = Some(thread);
        Ok(())
    }

    /// Codex: queues the lines `make` gives, whose answer comes to the
    /// receiver. `None` after a Stop or with no process.
    fn ask(
        &self,
        make: impl FnOnce(&mut codex::Codex, Answer) -> Vec<String>,
    ) -> Option<oneshot::Receiver<Result<Value, String>>> {
        let (tx, rx) = oneshot::channel();
        let gate = lock(&self.0.gate);
        let writer = gate.writer.as_ref().filter(|_| !gate.halted)?;
        let lines = make(&mut lock(&self.0.codex), tx);
        lines
            .into_iter()
            .all(|line| writer.send(line).is_ok())
            .then_some(rx)
    }

    /// Takes over a started process: its three pipes and its life.
    fn attach(&self, mut child: Child, files: Option<LiveFiles>) -> Result<(), String> {
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.start_kill();
            return Err("the agent's tool gave no stream".to_owned());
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
        // The cut turn may still use the token: the next one is bound only
        // after its `result` (`settled`).
        if self.0.busy.load(Ordering::SeqCst) || self.0.cut.load(Ordering::SeqCst) {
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
        let line = match self.0.provider {
            Provider::Codex => match lock(&self.0.codex).turn_start(prompt) {
                Some(line) => line,
                None => {
                    self.unbind();
                    return Err(Refused::Closed);
                }
            },
            _ => user_line(prompt),
        };
        self.0.busy.store(true, Ordering::SeqCst);
        if writer.send(line).is_err() {
            self.0.busy.store(false, Ordering::SeqCst);
            self.unbind();
            return Err(Refused::Closed);
        }
        self.touch();
        Ok(())
    }

    /// The events of the turn that `send` queued, ending with `Finished`.
    pub fn events(&self) -> impl Stream<Item = RunEvent> + Send + 'static {
        self.events_with_wait(OPEN_WAIT, crate::heartbeat::NO_EVENT_CEILING)
    }

    fn events_with_wait(
        &self,
        start: Duration,
        quiet: Duration,
    ) -> impl Stream<Item = RunEvent> + Send + 'static {
        stream::unfold(Some((self.clone(), start)), move |state| async move {
            let (live, wait) = state?;
            let next = {
                let mut out = live.0.out.lock().await;
                match out.as_mut() {
                    Some(out) if live.0.provider == Provider::Codex => {
                        // A missing start reply or completion must not strand
                        // the agent. Never replay a possibly delivered prompt.
                        match tokio::time::timeout(wait, out.recv()).await {
                            Ok(event) => event,
                            Err(_) => {
                                live.close();
                                Some(Out::Exited(Some("Codex stopped responding.".to_owned())))
                            }
                        }
                    }
                    Some(out) => out.recv().await,
                    None => None,
                }
            };
            match next {
                Some(Out::Event(event)) => Some((event, Some((live, quiet)))),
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

/// Who waits for Codex's answer to one request.
type Answer = oneshot::Sender<Result<Value, String>>;

/// Codex's answer to a request that `Live::ask` queued.
async fn answer(rx: Option<oneshot::Receiver<Result<Value, String>>>) -> Result<Value, String> {
    let rx = rx.ok_or_else(|| "stopped".to_owned())?;
    match tokio::time::timeout(OPEN_WAIT, rx).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(_)) => Err("`codex app-server` ended".to_owned()),
        Err(_) => Err("`codex app-server` did not answer".to_owned()),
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
#[allow(clippy::too_many_arguments)]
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
        // A message that cut a running turn goes out after that turn's one
        // `result`. If it never comes, the process is closed and the message
        // runs on the per-turn runner, which resumes the chat.
        let sent = if !live.settled().await {
            live.unbind();
            Err(Refused::Closed)
        } else {
            match live.ready(&request).await {
                Ok(()) => live.send(&request.prompt, allowed, bind.clone()),
                // A Stop during the start is a Stop: nothing else starts.
                Err(_) if live.is_halted() => Err(Refused::Stopped),
                Err(_) => Err(Refused::Closed),
            }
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
                // The usual runner gets a token of its own, with the same
                // tools: a late call of the closed process still carries the
                // old one and is refused, however late it connects (#363).
                // It is revoked when the turn ends or is stopped (the stream
                // is dropped). Only if no new one can be made does the turn
                // take the process's token; with neither it uses the block.
                let mut request = request;
                let (make, block) = lock(&live.0.fresh).take().unzip();
                let own = live.take_pass();
                // A new one drops (revokes) the process's token here.
                let pass = make.and_then(|make| make()).or(own);
                if pass.is_none()
                    && let Some(block) = block
                {
                    request.prompt = block;
                }
                live.close();
                let lost_tools = request.mcp.is_some() && pass.is_none();
                match (&pass, bind) {
                    (Some(pass), Some((owner, role))) => {
                        pass.bind(owner, role);
                        request.mcp = Some(pass.attach());
                    }
                    // The old token and its file are gone: no stale path.
                    (None, _) => request.mcp = None,
                    _ => {}
                }
                // The killed process is gone before the usual runner starts on
                // the same chat session.
                let killed = live.tree();
                let inner: Events = Box::pin(runner::tree::after(vec![killed], move || {
                    run(request, fallback_tree)
                }));
                let notice = lost_tools.then_some(RunEvent::Tools(false));
                let inner = stream::iter(notice).chain(inner);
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
            // Nothing else can reach the process, including approval replies.
            shared.tree.kill();
            break;
        }
    }
}

/// The `result` of a turn: no call with the token until the next turn, and
/// the turn's waiter is told.
fn end_turn(shared: &Shared, out: &mpsc::UnboundedSender<Out>, error: &mut Option<String>) {
    let gate = lock(&shared.gate);
    if let Some(pass) = lock(&shared.pass).as_ref() {
        pass.unbind();
    }
    shared.busy.store(false, Ordering::SeqCst);
    *lock(&shared.last) = Instant::now();
    drop(gate);
    let _ = out.send(Out::TurnEnd(error.take()));
}

/// The longest the reader waits for the pipes to close after the process ended.
const DRAIN: Duration = Duration::from_secs(5);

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
    // Set when the process ended while its children still held the pipe.
    let mut status = None;
    loop {
        let next = if status.is_some() {
            // The kill closes the pipe; a child that escaped it must not
            // hold the session busy for ever.
            match tokio::time::timeout(DRAIN, lines.next_line()).await {
                Ok(line) => line,
                Err(_) => {
                    eprintln!(
                        "live session: output still open {DRAIN:?} after the process ended; dropped"
                    );
                    break;
                }
            }
        } else {
            use iced::futures::future::{Either, select};
            let read = std::pin::pin!(lines.next_line());
            match select(read, std::pin::pin!(child.wait())).await {
                Either::Left((line, _)) => line,
                Either::Right((done, _)) => {
                    // Died or was killed from outside: whatever it started
                    // must not outlive it. A kill is safe to repeat.
                    status = Some(done);
                    shared.tree.kill();
                    continue;
                }
            }
        };
        let Ok(Some(line)) = next else { break };
        let mut line = line;
        if let Some(secret) = lock(&shared.secret).as_ref() {
            line = secret.hide(&line);
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (working, end) = match shared.provider {
            Provider::Codex => {
                // Its lock is let go before the gate is taken.
                let seen = lock(&shared.codex).read(&value, &mut pending, &mut error);
                if let codex::Seen::Answer(answer) = &seen
                    && let Some(writer) = lock(&shared.gate).writer.as_ref()
                {
                    let _ = writer.send(answer.clone());
                }
                (seen == codex::Seen::Working, seen == codex::Seen::TurnEnd)
            }
            _ => {
                runner::read_claude(&line, &value, &mut pending, &mut error);
                let working = matches!(value["type"].as_str(), Some("assistant" | "stream_event"));
                (working, value["type"] == "result")
            }
        };
        // A cut turn: what it still says is dropped, up to its end.
        if shared.cut.load(Ordering::SeqCst) {
            pending.clear();
            if end {
                error = None;
                // A working line racing interrupt() may have marked it busy
                // again. Settle both flags before admitting the next send.
                shared.busy.store(false, Ordering::SeqCst);
                shared.cut.store(false, Ordering::SeqCst);
            }
            continue;
        }
        if working {
            shared.busy.store(true, Ordering::SeqCst);
        }
        for event in pending.drain(..) {
            if let RunEvent::Tools(connected) = &event {
                *lock(&shared.tools) = Some(*connected);
            }
            let _ = out.send(Out::Event(event));
        }
        if end {
            end_turn(&shared, &out, &mut error);
        }
    }
    shared.dead.store(true, Ordering::SeqCst);
    // Release the sender so the writer task does not keep Shared alive
    // indefinitely after a crash or an idle process exit.
    lock(&shared.gate).writer.take();
    lock(&shared.codex).ended();
    // The session is dead (nothing new starts on it), so this ends only
    // this process's own tree. The tool ended by itself: its children go
    // with it (#359).
    shared.tree.kill();
    shared.busy.store(false, Ordering::SeqCst);
    // The process ended: its token and files go with it.
    drop(lock(&shared.pass).take());
    let status = match status {
        Some(done) => done,
        None => child.wait().await,
    };
    let stderr = match stderr {
        Some(handle) => tokio::time::timeout(DRAIN, handle).await.map_or_else(
            |_| {
                eprintln!(
                    "live session: stderr still open {DRAIN:?} after the process ended; dropped"
                );
                String::new()
            },
            Result::unwrap_or_default,
        ),
        None => String::new(),
    };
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
