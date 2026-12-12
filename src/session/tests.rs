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
        writeln!(out, r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"pid {pid} {prompt}"}}]}},"session_id":"s1"}}"#).unwrap();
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
    // Lines are read on a thread of their own, so a slow turn can see a
    // steer or an interrupt that comes while it runs.
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in stdin.lock().lines() {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    while let Ok(line) = rx.recv() {
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["type"] == "control_request" {
            continue;
        }
        assert_eq!(value["type"], "user");
        let mut prompt = value["message"]["content"].as_str().unwrap().to_owned();
        if prompt.contains("slow") {
            // Waits for a steer (ends the wait) or an interrupt (cuts it).
            if let Ok(next) = rx.recv_timeout(Duration::from_secs(5)) {
                let next: Value = serde_json::from_str(&next).unwrap();
                if next["type"] == "control_request" {
                    writeln!(out, r#"{{"type":"result","subtype":"error_during_execution","is_error":true,"result":"interrupted","session_id":"s1","num_turns":1}}"#).unwrap();
                    out.flush().unwrap();
                    continue;
                }
                prompt = format!(
                    "{prompt} + {}",
                    next["message"]["content"].as_str().unwrap()
                );
            }
        }
        answer(&mut out, &prompt);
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

pub(crate) fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

pub(crate) fn started(start_ms: u64) -> Live {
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
            pids.push(
                texts(&events)
                    .iter()
                    .map(|t| t.split_whitespace().nth(1).unwrap().to_owned())
                    .collect::<Vec<_>>(),
            );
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

#[test]
fn an_agent_that_may_not_start_gets_no_process_and_no_one_off_run() {
    runtime().block_on(async {
        let live = Live::new(&request("hi"));
        let events: Vec<RunEvent> = turn(
            live.clone(),
            request("hi"),
            false,
            Tree::default(),
            Vec::new(),
        )
        .collect()
        .await;
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], RunEvent::Finished { error: Some(_) }));
        // No process was started: nothing to write to.
        assert!(lock(&live.0.gate).writer.is_none());
        assert_eq!(live.send("x", true), Err(Refused::Closed));
    });
}

async fn until_busy(live: &Live) {
    for _ in 0..100 {
        if live.0.busy.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn a_steer_goes_into_the_running_turn_and_the_step_is_not_lost() {
    runtime().block_on(async {
        let live = started(0);
        // Nothing runs: nothing to steer.
        assert_eq!(live.steer("early", true), Err(Refused::Idle));
        live.send("slow job", true).unwrap();
        until_busy(&live).await;
        assert_eq!(live.steer("also this", false), Err(Refused::NotAllowed));
        live.steer("also this", true).unwrap();
        let events =
            tokio::time::timeout(Duration::from_secs(20), live.events().collect::<Vec<_>>())
                .await
                .unwrap();
        // One turn, answered once, with both messages in it.
        let said = texts(&events);
        assert_eq!(said.len(), 1);
        assert!(said[0].contains("slow job + also this"), "{said:?}");
        assert!(matches!(
            events.last(),
            Some(RunEvent::Finished { error: None })
        ));
        live.halt();
        assert_eq!(live.steer("late", true), Err(Refused::Stopped));
    });
}

#[test]
fn an_interrupt_ends_the_turn_and_the_process_answers_the_next_message() {
    runtime().block_on(async {
        let live = started(0);
        let first = texts(&one(&live, "hello").await)[0].clone();
        assert!(!live.interrupt(), "nothing runs, nothing to cut");
        live.send("slow job", true).unwrap();
        until_busy(&live).await;
        assert!(live.interrupt());
        // The next message: the cut turn's result is not its end.
        let events = one(&live, "next").await;
        let said = texts(&events);
        assert_eq!(said.len(), 1);
        assert!(said[0].ends_with("next"), "{said:?}");
        assert!(matches!(
            events.last(),
            Some(RunEvent::Finished { error: None })
        ));
        // The same process all along.
        let pid = |t: &str| t.split_whitespace().nth(1).unwrap().to_owned();
        assert_eq!(pid(&first), pid(&said[0]));
        assert!(!live.is_over());
        live.halt();
    });
}

#[test]
fn a_stop_after_an_interrupt_still_wins() {
    runtime().block_on(async {
        let live = started(0);
        live.send("slow job", true).unwrap();
        until_busy(&live).await;
        assert!(live.interrupt());
        live.halt();
        assert_eq!(live.send("again", true), Err(Refused::Stopped));
        assert!(live.is_over());
    });
}

#[test]
fn idle_time_is_counted_from_the_last_turn_and_not_while_one_runs() {
    runtime().block_on(async {
        let live = started(0);
        one(&live, "hi").await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(live.idle_for().unwrap() >= Duration::from_millis(100));
        live.send("slow job", true).unwrap();
        until_busy(&live).await;
        assert!(live.idle_for().is_none());
        live.steer("go on", true).unwrap();
        live.events().collect::<Vec<_>>().await;
        assert!(live.idle_for().unwrap() < Duration::from_millis(100));
        live.halt();
    });
}

#[test]
fn a_turn_waits_for_the_killed_process_before_it_starts() {
    runtime().block_on(async {
        let live = Live::new(&request("hi"));
        let old = Tree::default();
        let hold = runner::tree::pretend_stopping(&old);
        let mut events = Box::pin(turn(
            live.clone(),
            request("hi"),
            false,
            Tree::default(),
            vec![old],
        ));
        let started = Instant::now();
        let waiting = tokio::time::timeout(Duration::from_millis(200), events.next()).await;
        assert!(waiting.is_err(), "it did not wait");
        drop(hold);
        let first = tokio::time::timeout(Duration::from_secs(5), events.next()).await;
        assert!(matches!(
            first,
            Ok(Some(RunEvent::Finished { error: Some(_) }))
        ));
        assert!(started.elapsed() >= Duration::from_millis(200));
    });
}
