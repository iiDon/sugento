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
//! Not here yet (later PRs of #111): steering a busy agent, the Interrupt
//! button, idle close and the cap of live processes.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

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
    /// An earlier turn is still running (steering comes in a later PR).
    Busy,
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
        let line = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": prompt},
        })
        .to_string();
        self.0.busy.store(true, Ordering::SeqCst);
        if writer.send(line).is_err() {
            self.0.busy.store(false, Ordering::SeqCst);
            return Err(Refused::Closed);
        }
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

/// One turn through the live session. Any failure to use it (no process, a
/// Stop, a busy one) closes it and runs the turn on the per-turn runner
/// instead, in `fallback_tree`.
pub fn turn(
    live: Live,
    request: TurnRequest,
    allowed: bool,
    fallback_tree: Tree,
) -> impl Stream<Item = RunEvent> + Send + 'static {
    stream::once(async move {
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
            // Not allowed: the usual runner decides, the process stays.
            Err(Refused::NotAllowed) => Box::pin(runner::run(request, fallback_tree)),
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
        if matches!(value["type"].as_str(), Some("assistant" | "stream_event")) {
            shared.busy.store(true, Ordering::SeqCst);
        }
        for event in pending.drain(..) {
            let _ = out.send(Out::Event(event));
        }
        if value["type"] == "result" {
            shared.busy.store(false, Ordering::SeqCst);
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
mod tests {
    use super::*;
    use crate::model::Provider;
    use std::time::{Duration, Instant};
    use tokio::process::Command;

    const INIT: &str = r#"{"type":"system","subtype":"init","session_id":"s1","mcp_servers":[]}"#;
    const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"pong","session_id":"s1","num_turns":1,"usage":{"input_tokens":3,"output_tokens":4}}"#;

    /// The fake child. The tests start this test binary again with
    /// `SUGENTO_FAKE_CLAUDE` set; it then plays recorded stream-json lines
    /// and no real Claude runs. `live`: one line in, one turn out, until
    /// input ends. `turn`: reads all input, answers once, exits.
    #[test]
    fn fake_claude() {
        let Ok(mode) = std::env::var("SUGENTO_FAKE_CLAUDE") else {
            return;
        };
        use std::io::{BufRead, Write};
        let start: u64 = std::env::var("FAKE_START_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        std::thread::sleep(Duration::from_millis(start));
        let mut out = std::io::stdout();
        let pid = std::process::id();
        let answer = |out: &mut std::io::Stdout, prompt: &str| {
            let quoted = serde_json::to_string(prompt).unwrap();
            writeln!(out, r#"{{"type":"user","message":{{"role":"user","content":{quoted}}},"session_id":"s1","isReplay":true}}"#).unwrap();
            if prompt.contains("deny") {
                writeln!(out, r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"t1","name":"Bash","input":{{"command":"rm x"}}}}]}},"session_id":"s1"}}"#).unwrap();
                writeln!(out, r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t1","content":"Permission denied","is_error":true}}]}},"session_id":"s1"}}"#).unwrap();
            }
            if prompt.contains("die") {
                std::process::exit(3);
            }
            writeln!(out, r#"{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"po"}}}},"session_id":"s1"}}"#).unwrap();
            writeln!(out, r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"pid {pid}"}}]}},"session_id":"s1"}}"#).unwrap();
            writeln!(out, "{RESULT}").unwrap();
            out.flush().unwrap();
        };
        writeln!(out, "{INIT}").unwrap();
        out.flush().unwrap();
        let stdin = std::io::stdin();
        if mode == "turn" {
            let mut all = String::new();
            for line in stdin.lock().lines() {
                all.push_str(&line.unwrap());
            }
            answer(&mut out, &all);
            return;
        }
        for line in stdin.lock().lines() {
            let line = line.unwrap();
            let value: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(value["type"], "user");
            answer(&mut out, value["message"]["content"].as_str().unwrap());
        }
    }

    fn fake(mode: &str, start_ms: u64) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "session::tests::fake_claude", "--nocapture"])
            .env("SUGENTO_FAKE_CLAUDE", mode)
            .env("FAKE_START_MS", start_ms.to_string())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        command
    }

    fn request(prompt: &str) -> TurnRequest {
        TurnRequest {
            provider: Provider::Claude,
            model: "haiku".to_owned(),
            effort: String::new(),
            cwd: std::env::temp_dir(),
            session: None,
            prompt: prompt.to_owned(),
            full_access: false,
            mcp: None,
            plugins: Vec::new(),
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    fn started(start_ms: u64) -> Live {
        let live = Live::new(&request(""));
        let child = live.0.tree.spawn(&mut fake("live", start_ms)).unwrap();
        live.attach(child, None).unwrap();
        live
    }

    async fn one(live: &Live, prompt: &str) -> Vec<RunEvent> {
        live.send(prompt, true).unwrap();
        tokio::time::timeout(Duration::from_secs(20), live.events().collect::<Vec<_>>())
            .await
            .expect("the turn did not end")
    }

    fn texts(events: &[RunEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                RunEvent::Text(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn three_messages_are_one_process_and_each_turn_ends_once() {
        runtime().block_on(async {
            let live = started(0);
            let mut pids = Vec::new();
            for n in 0..3 {
                let events = one(&live, &format!("message {n}")).await;
                assert!(matches!(
                    events.last(),
                    Some(RunEvent::Finished { error: None })
                ));
                assert_eq!(
                    events
                        .iter()
                        .filter(|e| matches!(e, RunEvent::Finished { .. }))
                        .count(),
                    1
                );
                assert!(
                    events
                        .iter()
                        .any(|e| matches!(e, RunEvent::Session(s) if s == "s1"))
                );
                assert!(events.iter().any(|e| matches!(e, RunEvent::Delta(_))));
                pids.push(texts(&events));
            }
            assert_eq!(pids[0], pids[1]);
            assert_eq!(pids[1], pids[2]);
            live.halt();
        });
    }

    #[test]
    fn tokens_are_counted_once_per_turn() {
        runtime().block_on(async {
            let live = started(0);
            for _ in 0..2 {
                let events = one(&live, "hi").await;
                let usage: Vec<_> = events
                    .iter()
                    .filter(|e| {
                        matches!(
                            e,
                            RunEvent::Usage {
                                running_total: false,
                                ..
                            }
                        )
                    })
                    .collect();
                assert_eq!(usage.len(), 1);
            }
            live.halt();
        });
    }

    #[test]
    fn a_denied_tool_does_not_stall_the_turn() {
        runtime().block_on(async {
            let live = started(0);
            let events = one(&live, "please deny this").await;
            assert!(matches!(
                events.last(),
                Some(RunEvent::Finished { error: None })
            ));
            assert!(events.iter().any(|e| matches!(e, RunEvent::Row(_))));
            live.halt();
        });
    }

    #[test]
    fn a_second_message_while_a_turn_runs_is_refused_not_lost() {
        runtime().block_on(async {
            let live = started(0);
            live.send("first", true).unwrap();
            assert_eq!(live.send("second", true), Err(Refused::Busy));
            let events = live.events().collect::<Vec<_>>().await;
            assert!(matches!(events.last(), Some(RunEvent::Finished { .. })));
            // Free again.
            assert_eq!(texts(&one(&live, "third").await).len(), 1);
            live.halt();
        });
    }

    #[test]
    fn a_stop_wins_and_nothing_is_sent_after_it() {
        runtime().block_on(async {
            let live = started(0);
            one(&live, "hi").await;
            live.halt();
            assert_eq!(live.send("again", true), Err(Refused::Stopped));
            assert!(live.is_over());
            // The whole tree ends.
            for _ in 0..100 {
                if live.0.tree.gone() && live.0.dead.load(Ordering::SeqCst) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("the process did not end after the stop");
        });
    }

    #[test]
    fn a_stop_while_a_message_is_queued_drops_it() {
        runtime().block_on(async {
            let live = started(0);
            live.send("write me", true).unwrap();
            live.halt();
            let events = live.events().collect::<Vec<_>>().await;
            // The turn ends with the process, never with a clean result of
            // a message that came after the stop.
            assert!(matches!(events.last(), Some(RunEvent::Finished { .. })));
            assert_eq!(live.send("later", true), Err(Refused::Stopped));
        });
    }

    #[test]
    fn a_stop_during_the_spawn_ends_the_process_at_once() {
        runtime().block_on(async {
            let live = Live::new(&request(""));
            live.halt();
            assert!(live.0.tree.spawn(&mut fake("live", 0)).is_err());
            // Stop lands after the spawn returned, before attach.
            let other = Live::new(&request(""));
            let child = other.0.tree.spawn(&mut fake("live", 0)).unwrap();
            other.halt();
            assert!(other.attach(child, None).is_err());
            assert_eq!(other.send("x", true), Err(Refused::Stopped));
            assert!(other.ready(&request("")).await.is_err());
        });
    }

    #[test]
    fn a_user_stop_mark_refuses_the_message() {
        runtime().block_on(async {
            let live = started(0);
            assert_eq!(live.send("hi", false), Err(Refused::NotAllowed));
            // Refused for the mark only: the process is still good.
            assert_eq!(texts(&one(&live, "hi").await).len(), 1);
            live.halt();
        });
    }

    #[test]
    fn a_process_that_dies_mid_turn_fails_the_turn_and_is_closed() {
        runtime().block_on(async {
            let live = started(0);
            let events = one(&live, "please die").await;
            assert!(matches!(
                events.last(),
                Some(RunEvent::Finished { error: Some(_) })
            ));
            for _ in 0..50 {
                if live.0.dead.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert_eq!(live.send("next", true), Err(Refused::Closed));
        });
    }

    #[test]
    fn a_changed_setting_means_the_process_does_not_fit() {
        let live = Live::new(&request(""));
        assert!(live.fits(&request("x")));
        let mut other = request("x");
        other.model = "opus".to_owned();
        assert!(!live.fits(&other));
        let mut other = request("x");
        other.full_access = true;
        assert!(!live.fits(&other));
        let mut other = request("x");
        other.effort = "high".to_owned();
        assert!(!live.fits(&other));
        // A turn with a token never uses it.
        live.halt();
        assert!(!live.fits(&request("x")));
    }

    #[test]
    fn the_live_command_is_claude_command_plus_the_stream_flags() {
        let (command, _files) = runtime().block_on(runner::live_command(&request("hi")));
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let has = |flag: &str| args.iter().any(|a| a == flag);
        assert!(has("-p") && has("--verbose") && has("--include-partial-messages"));
        assert!(has("--replay-user-messages") && has("--strict-mcp-config"));
        let after = |flag: &str| {
            let at = args.iter().position(|a| a == flag).unwrap();
            args[at + 1].clone()
        };
        assert_eq!(after("--input-format"), "stream-json");
        assert_eq!(after("--output-format"), "stream-json");
        assert_eq!(after("--permission-prompts"), "none");
        assert_eq!(after("--setting-sources"), "user");
        // The prompt is not an argument, and no token is anywhere.
        assert!(!args.iter().any(|a| a == "hi"));
        assert!(!args.iter().any(|a| a.to_lowercase().contains("token")));
        assert!(!args.iter().any(|a| a.contains("SUGENTO")));
    }

    /// "Send to first output" (the #226 metric) on the fake child, which
    /// takes `START` ms to start like the real tool's start-up. Per-turn
    /// pays it for every message; the live session only for the first.
    #[test]
    fn send_to_first_output_per_turn_against_live() {
        const START: u64 = 400;
        runtime().block_on(async {
            // Per turn: a new process for each message.
            let mut per_turn = Vec::new();
            for _ in 0..3 {
                let tree = Tree::default();
                let sent = Instant::now();
                let mut child = tree.spawn(&mut fake("turn", START)).unwrap();
                let mut stdin = child.stdin.take().unwrap();
                stdin.write_all(b"hello").await.unwrap();
                drop(stdin);
                let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
                while let Some(line) = lines.next_line().await.unwrap() {
                    if line.contains("text_delta") {
                        per_turn.push(sent.elapsed());
                        break;
                    }
                }
                tree.kill();
            }
            // Live: the same three messages in one process.
            let live = started(START);
            let mut live_times = Vec::new();
            for _ in 0..3 {
                let sent = Instant::now();
                live.send("hello", true).unwrap();
                let mut events = Box::pin(live.events());
                while let Some(event) = events.next().await {
                    if matches!(event, RunEvent::Delta(_)) {
                        live_times.push(sent.elapsed());
                        break;
                    }
                }
                while let Some(event) = events.next().await {
                    if matches!(event, RunEvent::Finished { .. }) {
                        break;
                    }
                }
            }
            live.halt();
            println!("send to first output, per turn: {per_turn:?}");
            println!("send to first output, live:     {live_times:?}");
            // The 2nd and 3rd message do not pay the start.
            for later in &live_times[1..] {
                assert!(*later < Duration::from_millis(START / 2), "{live_times:?}");
            }
            for each in &per_turn {
                assert!(*each >= Duration::from_millis(START), "{per_turn:?}");
            }
        });
    }
}
