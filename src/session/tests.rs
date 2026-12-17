use super::*;
use crate::model::Provider;
use iced::futures::StreamExt;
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
    if mode == "sleeper" {
        // A tool's child process: lives until it is killed.
        std::thread::sleep(Duration::from_secs(20));
        return;
    }
    std::thread::sleep(Duration::from_millis(start));
    if mode == "codex" {
        fake_codex();
        return;
    }
    let mut out = std::io::stdout();
    let pid = std::process::id();
    let echo_line = |out: &mut std::io::Stdout, text: &str| {
        let quoted = serde_json::to_string(text).unwrap();
        writeln!(out, r#"{{"type":"user","message":{{"role":"user","content":{quoted}}},"session_id":"s1","isReplay":true}}"#).unwrap();
    };
    let answer = |out: &mut std::io::Stdout, prompt: &str, echo: bool| {
        if echo {
            echo_line(out, prompt);
        }
        if prompt.contains("deny") {
            writeln!(out, r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"t1","name":"Bash","input":{{"command":"rm x"}}}}]}},"session_id":"s1"}}"#).unwrap();
            writeln!(out, r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t1","content":"Permission denied","is_error":true}}]}},"session_id":"s1"}}"#).unwrap();
        }
        if let Some(said) = prompt.strip_prefix("oops ") {
            eprintln!("{said}");
            std::process::exit(3);
        }
        if let Some(said) = prompt.strip_prefix("echo ") {
            let quoted = serde_json::to_string(said).unwrap();
            writeln!(out, r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":{quoted}}}]}},"session_id":"s1"}}"#).unwrap();
        }
        if prompt.contains("slow") {
            // Held until the test creates the release file (it is taken
            // away again), so the order does not depend on any delay. The
            // long cap only ends a lost fake.
            if let Ok(path) = std::env::var("FAKE_RELEASE") {
                let end = Instant::now() + Duration::from_secs(60);
                while std::fs::remove_file(&path).is_err() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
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
        answer(&mut out, &all, true);
        return;
    }
    // Lines are read on a thread of their own, so a slow turn can see an
    // interrupt that comes while it runs.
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
        let prompt = value["message"]["content"].as_str().unwrap().to_owned();
        // "slow job" and the like hang until interrupted; a bare "slow" is the
        // token tests' turn, held by a release file inside `answer`.
        if !prompt.contains("slow") || prompt == "slow" {
            answer(&mut out, &prompt, true);
            continue;
        }
        // What the real tool does (recorded with claude 2.1.341 on haiku):
        // the message is echoed first.
        echo_line(&mut out, &prompt);
        // Like a tool call: a child process that runs for the whole turn.
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "session::tests::fake_claude", "--nocapture"])
            .env("SUGENTO_FAKE_CLAUDE", "sleeper")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        writeln!(out, r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"child {}"}}]}},"session_id":"s1"}}"#, child.id()).unwrap();
        out.flush().unwrap();
        if prompt.contains("crash") {
            out.flush().unwrap();
            // A hard death with the child still running.
            std::process::exit(9);
        }
        // Waits for an interrupt while the turn runs.
        let Ok(next) = rx.recv_timeout(Duration::from_secs(30)) else {
            answer(&mut out, &prompt, false);
            continue;
        };
        let next: Value = serde_json::from_str(&next).unwrap();
        if next["type"] == "control_request" {
            if prompt.contains("mute") {
                // No answer at all, and the tool call keeps running.
                continue;
            }
            // The tool call is cancelled, as the real tool does.
            let _ = child.kill();
            let _ = child.wait();
            // `control_response` first, then the one `result` of the cut turn.
            let id = next["request_id"].as_str().unwrap();
            writeln!(out, r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{id}","response":{{"still_queued":[]}}}}}}"#).unwrap();
            writeln!(out, r#"{{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"s1","num_turns":1}}"#).unwrap();
            out.flush().unwrap();
            continue;
        }
        // No other line is expected while a turn runs: it just goes on.
        answer(&mut out, &prompt, false);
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
    // After an Interrupt the next message waits for the cut turn's result.
    live.settled().await;
    live.send(prompt, true, None).unwrap();
    tokio::time::timeout(Duration::from_secs(120), live.events().collect::<Vec<_>>())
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
        // A bare "slow" turn is held by the fake until the release file
        // exists, so the first turn cannot end before the second send.
        let release = std::env::temp_dir().join(format!(
            "sugento-session-refused-busy-{}.release",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&release);
        let live = Live::new(&request(""));
        let mut command = fake("live", 0);
        command.env("FAKE_RELEASE", &release);
        let child = live.0.tree.spawn(&mut command).unwrap();
        live.attach(child, None).unwrap();
        live.send("slow", true, None).unwrap();
        assert_eq!(live.send("second", true, None), Err(Refused::Busy));
        std::fs::write(&release, "").unwrap();
        // A release that did not reach the fake fails here, it does not
        // pass slowly.
        let events =
            tokio::time::timeout(Duration::from_secs(120), live.events().collect::<Vec<_>>())
                .await
                .expect("the turn was not released");
        assert!(matches!(events.last(), Some(RunEvent::Finished { .. })));
        // The refused message was not sent: only the first turn answered.
        assert_eq!(texts(&events).len(), 1);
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
        assert_eq!(live.send("again", true, None), Err(Refused::Stopped));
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
        live.send("write me", true, None).unwrap();
        live.halt();
        let events = live.events().collect::<Vec<_>>().await;
        // The turn ends with the process, never with a clean result of
        // a message that came after the stop.
        assert!(matches!(events.last(), Some(RunEvent::Finished { .. })));
        assert_eq!(live.send("later", true, None), Err(Refused::Stopped));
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
        assert_eq!(other.send("x", true, None), Err(Refused::Stopped));
        assert!(other.ready(&request("")).await.is_err());
    });
}

#[test]
fn a_user_stop_mark_refuses_the_message() {
    runtime().block_on(async {
        let live = started(0);
        assert_eq!(live.send("hi", false, None), Err(Refused::NotAllowed));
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
        assert_eq!(live.send("next", true, None), Err(Refused::Closed));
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
            live.send("hello", true, None).unwrap();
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
            None,
            Tree::default(),
            Vec::new(),
        )
        .collect()
        .await;
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], RunEvent::Finished { error: Some(_) }));
        // No process was started: nothing to write to.
        assert!(lock(&live.0.gate).writer.is_none());
        assert_eq!(live.send("x", true, None), Err(Refused::Closed));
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
fn an_interrupt_ends_the_turn_and_the_process_answers_the_next_message() {
    runtime().block_on(async {
        let live = started(0);
        let first = texts(&one(&live, "hello").await)[0].clone();
        assert!(!live.interrupt(), "nothing runs, nothing to cut");
        live.send("slow job", true, None).unwrap();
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
        live.send("slow job", true, None).unwrap();
        until_busy(&live).await;
        assert!(live.interrupt());
        live.halt();
        assert_eq!(live.send("again", true, None), Err(Refused::Stopped));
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
        live.send("slow job", true, None).unwrap();
        until_busy(&live).await;
        assert!(live.idle_for().is_none());
        assert!(live.interrupt());
        assert!(live.idle_for().is_none());
        one(&live, "again").await;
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
            None,
            Tree::default(),
            vec![old],
        ));
        let started = Instant::now();
        let waiting = tokio::time::timeout(Duration::from_millis(200), events.next()).await;
        assert!(waiting.is_err(), "it did not wait");
        drop(hold);
        let first = tokio::time::timeout(Duration::from_secs(120), events.next()).await;
        assert!(matches!(
            first,
            Ok(Some(RunEvent::Finished { error: Some(_) }))
        ));
        assert!(started.elapsed() >= Duration::from_millis(200));
    });
}

#[test]
fn an_interrupt_with_no_result_closes_the_process_instead_of_hanging() {
    runtime().block_on(async {
        let live = started(0);
        live.set_cut_wait(Duration::from_millis(300));
        live.send("slow mute", true, None).unwrap();
        until_busy(&live).await;
        assert!(live.interrupt());
        for _ in 0..100 {
            if live.is_over() && live.0.tree.gone() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(live.is_over() && live.0.tree.gone());
        // Over: it is idle for the reaper, and the app starts a new process.
        assert!(live.idle_for().is_some());
        assert!(!live.fits(&request("x")));
    });
}

#[test]
fn an_interrupt_that_is_answered_does_not_close_the_process() {
    runtime().block_on(async {
        let live = started(0);
        let wait = Duration::from_secs(3);
        live.set_cut_wait(wait);
        live.send("slow job", true, None).unwrap();
        // The fake says "child" once its tool call runs and it waits for the
        // Interrupt; a slow start (a process spawn under load) is not the
        // answer being late.
        let mut events = Box::pin(live.events());
        loop {
            match tokio::time::timeout(Duration::from_secs(120), events.next())
                .await
                .expect("the turn did not start")
            {
                Some(RunEvent::Text(text)) if text.starts_with("child") => break,
                Some(_) => {}
                None => panic!("the turn ended"),
            }
        }
        let cut_at = Instant::now();
        assert!(live.interrupt());
        // Answered (a slow machine may take a while), then past the time limit.
        for _ in 0..400 {
            if !live.0.cut.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!live.0.cut.load(Ordering::SeqCst), "no answer");
        // Past the time limit, counted from the Interrupt, however late the
        // answer came.
        tokio::time::sleep(
            (cut_at + wait + Duration::from_millis(300)).saturating_duration_since(Instant::now()),
        )
        .await;
        assert!(!live.is_over());
        assert_eq!(texts(&one(&live, "next").await).len(), 1);
        live.halt();
    });
}

#[test]
fn the_fallback_starts_only_after_the_killed_process_is_gone() {
    runtime().block_on(async {
        let live = started(0);
        // A process that ended: the message cannot be sent.
        live.0.dead.store(true, Ordering::SeqCst);
        let seen = Arc::new(AtomicBool::new(false));
        let (flag, tree) = (seen.clone(), live.tree());
        let mut events = Box::pin(turn_with(
            live.clone(),
            request("hi"),
            true,
            None,
            Tree::default(),
            Vec::new(),
            move |_, _| {
                flag.store(tree.gone(), Ordering::SeqCst);
                Box::pin(stream::once(async { RunEvent::Finished { error: None } }))
            },
        ));
        let first = tokio::time::timeout(Duration::from_secs(120), events.next()).await;
        assert!(matches!(
            first,
            Ok(Some(RunEvent::Finished { error: None }))
        ));
        assert!(
            seen.load(Ordering::SeqCst),
            "it started before the tree was gone"
        );
    });
}

#[test]
fn a_message_that_cut_a_turn_goes_out_as_the_next_turn_on_the_same_process() {
    runtime().block_on(async {
        let live = started(0);
        let first = texts(&one(&live, "hello").await)[0].clone();
        live.send("slow job", true, None).unwrap();
        until_busy(&live).await;
        assert!(live.interrupt());
        // The user's message, as the app starts it right after the cut.
        let events: Vec<RunEvent> = tokio::time::timeout(
            Duration::from_secs(120),
            turn(
                live.clone(),
                request("the new message"),
                true,
                None,
                Tree::default(),
                Vec::new(),
            )
            .collect(),
        )
        .await
        .unwrap();
        // One message, one turn, one result; the cut turn's result is not it.
        let said = texts(&events);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].ends_with("the new message"), "{said:?}");
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, RunEvent::Finished { .. }))
                .count(),
            1
        );
        assert!(matches!(
            events.last(),
            Some(RunEvent::Finished { error: None })
        ));
        // The same process all along.
        let pid = |t: &str| t.split_whitespace().nth(1).unwrap().to_owned();
        assert_eq!(pid(&first), pid(&said[0]));
        live.halt();
    });
}

#[test]
fn a_cut_with_no_result_sends_the_message_on_a_fresh_run_not_a_stop() {
    runtime().block_on(async {
        let live = started(0);
        live.set_cut_wait(Duration::from_millis(300));
        live.send("slow mute", true, None).unwrap();
        until_busy(&live).await;
        assert!(live.interrupt());
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let events: Vec<RunEvent> = tokio::time::timeout(
            Duration::from_secs(120),
            turn_with(
                live.clone(),
                request("the new message"),
                true,
                None,
                Tree::default(),
                Vec::new(),
                move |_, _| {
                    flag.store(true, Ordering::SeqCst);
                    Box::pin(stream::once(async { RunEvent::Finished { error: None } }))
                },
            )
            .collect(),
        )
        .await
        .expect("the next turn hung");
        assert!(ran.load(Ordering::SeqCst), "the message was not sent on");
        assert!(matches!(
            events.last(),
            Some(RunEvent::Finished { error: None })
        ));
        assert!(live.is_over());
    });
}

#[test]
fn a_stop_while_the_message_waits_for_the_cut_wins() {
    runtime().block_on(async {
        let live = started(0);
        live.set_cut_wait(Duration::from_secs(30));
        live.send("slow mute", true, None).unwrap();
        until_busy(&live).await;
        assert!(live.interrupt());
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let stream = turn_with(
            live.clone(),
            request("the new message"),
            true,
            None,
            Tree::default(),
            Vec::new(),
            move |_, _| {
                flag.store(true, Ordering::SeqCst);
                Box::pin(stream::once(async { RunEvent::Finished { error: None } }))
            },
        );
        let waiting = tokio::spawn(stream.collect::<Vec<_>>());
        tokio::time::sleep(Duration::from_millis(200)).await;
        live.halt();
        let events = tokio::time::timeout(Duration::from_secs(120), waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            events.last(),
            Some(RunEvent::Finished { error: Some(e) }) if e == "Stopped."
        ));
        assert!(
            !ran.load(Ordering::SeqCst),
            "something started after the Stop"
        );
    });
}

fn pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
    }
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
    }
}

/// The pid of the tool call's child, from the turn's own output.
async fn child_of_the_turn(live: &Live) -> u32 {
    let mut events = Box::pin(live.events());
    while let Some(event) = tokio::time::timeout(Duration::from_secs(120), events.next())
        .await
        .expect("no output")
    {
        if let RunEvent::Text(text) = event
            && let Some(pid) = text.strip_prefix("child ")
        {
            return pid.trim().parse().unwrap();
        }
    }
    panic!("the turn had no child");
}

async fn gone_within(pid: u32, secs: u64) -> bool {
    for _ in 0..secs * 20 {
        if !pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[test]
fn an_urgent_cut_leaves_no_child_process_of_the_cut_step() {
    runtime().block_on(async {
        let live = started(0);
        live.send("slow job", true, None).unwrap();
        let pid = child_of_the_turn(&live).await;
        assert!(pid_alive(pid));
        assert!(live.interrupt());
        assert!(
            gone_within(pid, 10).await,
            "the child of the cut step runs on"
        );
        // The process itself is still there for the next turn.
        assert_eq!(texts(&one(&live, "next").await).len(), 1);
        live.halt();
    });
}

#[test]
fn a_process_that_dies_from_outside_takes_its_children_with_it() {
    runtime().block_on(async {
        let live = started(0);
        live.send("slow crash", true, None).unwrap();
        let pid = child_of_the_turn(&live).await;
        assert!(gone_within(pid, 15).await, "the child outlived its parent");
        assert!(!live.0.gate.lock().unwrap().halted, "not a user Stop");
        assert_eq!(live.send("next", true, None), Err(Refused::Closed));
    });
}

#[test]
fn a_cut_that_gets_no_answer_still_leaves_no_child_process() {
    runtime().block_on(async {
        let live = started(0);
        live.set_cut_wait(Duration::from_millis(300));
        live.send("slow mute", true, None).unwrap();
        let pid = child_of_the_turn(&live).await;
        assert!(live.interrupt());
        // The whole tree is killed after the time limit, the child with it.
        assert!(gone_within(pid, 15).await, "the child survived the close");
        assert!(live.is_over());
    });
}

#[test]
fn a_send_while_the_cut_is_open_is_refused_and_binds_no_token() {
    use token::{fixture, owner, role, who};
    runtime().block_on(async {
        let f = fixture("cutbind", 0);
        f.live
            .send("slow job", true, Some((owner(1), role())))
            .unwrap();
        until_busy(&f.live).await;
        assert!(f.live.interrupt());
        // The cut turn may still run: the next turn is not bound yet.
        assert_eq!(
            f.live.send("next", true, Some((owner(2), role()))),
            Err(Refused::Busy)
        );
        assert_eq!(who(&f), None);
        // Once the cut turn's result is in, it is.
        assert!(f.live.settled().await);
        // The product guarantee is in `send`: it binds under the `gate` lock
        // before it writes the line and returns Ok, so a successful send
        // means the token is bound. A bare "slow" is held until released, so
        // the end of the turn (which unbinds the token) cannot come before
        // this check, which then sees exactly that binding.
        f.live.send("slow", true, Some((owner(2), role()))).unwrap();
        assert_eq!(who(&f), Some(2));
        f.live.halt();
    });
}

#[test]
fn after_a_cut_with_no_answer_the_fallback_turn_gets_a_new_token() {
    use token::{fixture, owner, role};
    runtime().block_on(async {
        let f = fixture("fresh", 0);
        f.live.set_cut_wait(Duration::from_millis(300));
        f.live
            .send("slow mute", true, Some((owner(1), role())))
            .unwrap();
        until_busy(&f.live).await;
        assert!(f.live.interrupt());
        // The closed process took its token; the app gives one for this turn.
        let made = Arc::new(AtomicBool::new(false));
        let (flag, server) = (made.clone(), f.server.clone());
        f.live.set_fresh(
            Box::new(move || {
                flag.store(true, Ordering::SeqCst);
                server.pass(owner(2), role()).ok()
            }),
            "block".into(),
        );
        let seen = Arc::new(Mutex::new(None));
        let slot = seen.clone();
        let events: Vec<RunEvent> = tokio::time::timeout(
            Duration::from_secs(120),
            turn_with(
                f.live.clone(),
                TurnRequest {
                    mcp: Some(f.attach.clone()),
                    ..request("the new message")
                },
                true,
                Some((owner(2), role())),
                Tree::default(),
                Vec::new(),
                move |request, _| {
                    *slot.lock().unwrap() = request.mcp.clone();
                    Box::pin(stream::once(async { RunEvent::Finished { error: None } }))
                },
            )
            .collect(),
        )
        .await
        .expect("the next turn hung");
        assert!(matches!(
            events.last(),
            Some(RunEvent::Finished { error: None })
        ));
        assert!(made.load(Ordering::SeqCst));
        let attach = seen.lock().unwrap().clone().expect("the turn had no tools");
        // A new token, not the revoked one.
        assert_ne!(attach.token, f.attach.token);
        assert!(f.server.owner(&f.attach.token).is_none());
    });
}

#[test]
fn a_fallback_from_a_busy_process_gets_a_new_token_and_revokes_the_old_one() {
    use token::{fixture, owner, role};
    runtime().block_on(async {
        let f = fixture("busy-fresh", 0);
        // Turn 1 is held, so turn 2 finds the process busy and falls back
        // while the process still has its token (#363).
        f.live.send("slow", true, Some((owner(1), role()))).unwrap();
        let server = f.server.clone();
        f.live.set_fresh(
            Box::new(move || server.pass(owner(2), role()).ok()),
            "block".into(),
        );
        let seen = Arc::new(Mutex::new(None));
        let (slot, server) = (seen.clone(), f.server.clone());
        let events: Vec<RunEvent> = tokio::time::timeout(
            Duration::from_secs(120),
            turn_with(
                f.live.clone(),
                TurnRequest {
                    mcp: Some(f.attach.clone()),
                    ..request("the new message")
                },
                true,
                Some((owner(2), role())),
                Tree::default(),
                Vec::new(),
                move |request, _| {
                    let bound = request
                        .mcp
                        .as_ref()
                        .and_then(|attach| server.owner(&attach.token));
                    *slot.lock().unwrap() = request.mcp.clone().zip(bound);
                    Box::pin(stream::once(async { RunEvent::Finished { error: None } }))
                },
            )
            .collect(),
        )
        .await
        .expect("the next turn hung");
        assert!(matches!(
            events.last(),
            Some(RunEvent::Finished { error: None })
        ));
        let (attach, bound) = seen.lock().unwrap().clone().expect("the turn had no tools");
        // Turn 2 has a token no process held, bound to turn 2; the process's
        // is revoked, so a late call of turn 1 cannot count for turn 2.
        assert_ne!(attach.token, f.attach.token);
        assert_eq!(bound, owner(2));
        assert!(f.server.owner(&f.attach.token).is_none());
    });
}

#[test]
fn a_fallback_without_a_fresh_token_uses_the_block_prompt() {
    use token::{fixture, owner, role};
    runtime().block_on(async {
        let f = fixture("no-fresh", 0);
        f.live.set_fresh(Box::new(|| None), "block and mail".into());
        f.live.mark_timed_out_for_test();
        let events: Vec<_> = turn_with(
            f.live.clone(),
            TurnRequest {
                mcp: Some(f.attach.clone()),
                ..request("tools and mail")
            },
            true,
            Some((owner(2), role())),
            Tree::default(),
            Vec::new(),
            |request, _| {
                assert!(request.mcp.is_none());
                assert_eq!(request.prompt, "block and mail");
                Box::pin(stream::once(async { RunEvent::Finished { error: None } }))
            },
        )
        .collect()
        .await;
        assert!(matches!(events.first(), Some(RunEvent::Tools(false))));
    });
}

/// A server and a live session that holds one token for its whole life.
pub(crate) mod token {
    use super::*;
    use crate::mcp::{Attach, Owner, Server};
    use crate::model::Role;

    pub(crate) fn owner(turn: u64) -> Owner {
        Owner {
            project: 0,
            agent: 1,
            turn,
        }
    }

    pub(crate) fn role() -> Role {
        Role::Worker { repo: 0, card: 1 }
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("sugento-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Not made with `folder`: that one wipes the folder of the server, and
    /// the token's file with it.
    fn release(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "sugento-session-{name}-{}.release",
            std::process::id()
        ))
    }

    pub(crate) struct Fixture {
        /// The file that lets a held "slow" turn of the fake go on.
        pub(crate) release: std::path::PathBuf,
        pub(crate) server: Server,
        pub(crate) live: Live,
        pub(crate) attach: Attach,
        bearer: String,
    }

    pub(crate) fn fixture(name: &str, start_ms: u64) -> Fixture {
        let (server, _listener) = Server::bind(folder(name)).unwrap();
        let pass = server.pass(owner(1), role()).unwrap();
        let attach = pass.attach();
        let text = std::fs::read_to_string(&attach.config).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        let bearer = value["mcpServers"]["sugento"]["headers"]["Authorization"]
            .as_str()
            .unwrap()
            .trim_start_matches("Bearer ")
            .to_owned();
        let live = Live::new(&TurnRequest {
            mcp: Some(attach.clone()),
            ..request("")
        });
        live.adopt(pass);
        let mut command = fake("live", start_ms);
        let release = release(name);
        command.env("FAKE_RELEASE", &release);
        let child = live.0.tree.spawn(&mut command).unwrap();
        live.attach(child, None).unwrap();
        Fixture {
            server,
            live,
            attach,
            bearer,
            release,
        }
    }

    pub(crate) fn who(f: &Fixture) -> Option<u64> {
        f.server
            .owner(&f.attach.token)
            .map(|o| o.turn)
            .filter(|turn| *turn != crate::mcp::IDLE)
    }

    // Flake #320 was a race in this test, not in the binding: the fake used
    // to answer at once, so the end of the turn (which unbinds the token)
    // could come before the check below. The binding itself is made under
    // the session lock before the line is written.
    #[test]
    fn a_call_between_turns_is_refused_and_each_turn_is_bound_to_its_own_number() {
        runtime().block_on(async {
            let f = fixture("between", 0);
            assert_eq!(who(&f), Some(1));
            for turn in 1..=3 {
                f.live
                    .send("slow", true, Some((owner(turn), role())))
                    .unwrap();
                // The fake holds the turn until released, so the end of
                // the turn cannot come first: the token is this turn's.
                assert_eq!(who(&f), Some(turn));
                std::fs::write(&f.release, "").unwrap();
                // A release that did not reach the fake fails here, it
                // does not pass slowly.
                tokio::time::timeout(
                    Duration::from_secs(120),
                    f.live.events().collect::<Vec<_>>(),
                )
                .await
                .expect("the turn was not released");
                // Between turns: refused.
                assert_eq!(who(&f), None);
            }
            f.live.halt();
        });
    }

    #[test]
    fn a_call_after_a_stop_is_refused_and_the_files_are_gone() {
        runtime().block_on(async {
            let f = fixture("stop", 0);
            // "slow", not "hi": the fake answers "hi" at once and the end of
            // that turn unbinds the token, so the check below could lose the
            // same race as the cut/bind test. A held turn keeps it bound.
            f.live.send("slow", true, Some((owner(1), role()))).unwrap();
            assert_eq!(who(&f), Some(1));
            f.live.halt();
            assert_eq!(who(&f), None);
            assert!(!f.attach.config.exists());
            assert_eq!(
                f.live.send("again", true, Some((owner(2), role()))),
                Err(Refused::Stopped)
            );
            assert_eq!(who(&f), None);
        });
    }

    #[test]
    fn a_stop_between_the_bind_and_the_write_leaves_no_working_token() {
        runtime().block_on(async {
            let f = fixture("race", 300);
            f.live.send("hi", true, Some((owner(1), role()))).unwrap();
            f.live.halt();
            assert_eq!(who(&f), None);
            let events = f.live.events().collect::<Vec<_>>().await;
            assert!(texts(&events).is_empty());
            assert_eq!(
                f.live.send("late", true, Some((owner(2), role()))),
                Err(Refused::Stopped)
            );
            assert_eq!(who(&f), None);
        });
    }

    #[test]
    fn the_token_is_in_no_argument_or_variable_and_is_hidden_in_output() {
        runtime().block_on(async {
            let f = fixture("hidden", 0);
            let request = TurnRequest {
                mcp: Some(f.attach.clone()),
                ..request("hi")
            };
            let (command, _files) = runner::live_command(&request).await;
            let args: Vec<String> = command
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(args.iter().all(|a| !a.contains(&f.bearer)));
            let envs: Vec<String> = command
                .as_std()
                .get_envs()
                .map(|(k, v)| {
                    let v = v.map(|v| v.to_string_lossy().into_owned());
                    format!("{}={}", k.to_string_lossy(), v.unwrap_or_default())
                })
                .collect();
            assert!(envs.iter().all(|e| !e.contains(&f.bearer)));
            // Output that repeats it (a tool echoing the config) is hidden.
            f.live
                .send(
                    &format!("echo leaked {}", f.bearer),
                    true,
                    Some((owner(1), role())),
                )
                .unwrap();
            let events = f.live.events().collect::<Vec<_>>().await;
            let shown = texts(&events);
            assert!(!shown.is_empty());
            assert!(shown.iter().all(|t| !t.contains(&f.bearer)));
            assert!(shown.iter().any(|t| t.contains("***")));
            f.live.halt();
        });
    }

    #[test]
    fn no_token_file_is_left_when_the_process_dies() {
        runtime().block_on(async {
            let f = fixture("crash", 0);
            f.live
                .send("please die", true, Some((owner(1), role())))
                .unwrap();
            f.live.events().collect::<Vec<_>>().await;
            for _ in 0..50 {
                if !f.attach.config.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(!f.attach.config.exists());
            assert_eq!(who(&f), None);
        });
    }

    #[test]
    fn the_start_of_the_app_clears_a_token_file_left_by_a_crash() {
        let dir = folder("sweep");
        std::fs::create_dir_all(&dir).unwrap();
        let left = dir.join("999-1.json");
        std::fs::write(&left, "{}").unwrap();
        let (_server, _listener) = Server::bind(dir).unwrap();
        assert!(!left.exists());
    }

    #[test]
    fn a_session_fits_the_next_turn_whatever_the_paths_but_not_a_turn_without_the_server() {
        let (server, _listener) = Server::bind(folder("fits")).unwrap();
        let first = server.pass(owner(1), role()).unwrap();
        let second = server.pass(owner(2), role()).unwrap();
        let with = |pass: &crate::mcp::Pass| TurnRequest {
            mcp: Some(pass.attach()),
            ..request("x")
        };
        let live = Live::new(&with(&first));
        assert!(live.fits(&with(&second)));
        assert!(!live.fits(&request("x")));
    }

    #[test]
    fn a_turn_that_may_not_start_leaves_the_token_refused() {
        runtime().block_on(async {
            let f = fixture("notallowed", 0);
            let events: Vec<_> = turn(
                f.live.clone(),
                TurnRequest {
                    mcp: Some(f.attach.clone()),
                    ..request("hi")
                },
                false,
                Some((owner(2), role())),
                Tree::default(),
                Vec::new(),
            )
            .collect()
            .await;
            assert!(matches!(events[0], RunEvent::Finished { error: Some(_) }));
            assert_eq!(who(&f), None);
            f.live.halt();
        });
    }

    #[test]
    fn another_role_cannot_use_the_process() {
        runtime().block_on(async {
            let f = fixture("role", 0);
            f.live.send("hi", true, Some((owner(1), role()))).unwrap();
            f.live.events().collect::<Vec<_>>().await;
            let other = Role::Lead { repo: 0 };
            assert_eq!(
                f.live.send("hi", true, Some((owner(2), other))),
                Err(Refused::Closed)
            );
            // Nothing was bound for the refused turn.
            assert_eq!(who(&f), None);
            f.live.halt();
        });
    }

    #[test]
    fn the_error_text_of_a_dead_process_does_not_show_the_token() {
        runtime().block_on(async {
            let f = fixture("stderr", 0);
            f.live
                .send(
                    &format!("oops {} was here", f.bearer),
                    true,
                    Some((owner(1), role())),
                )
                .unwrap();
            let events = f.live.events().collect::<Vec<_>>().await;
            let Some(RunEvent::Finished { error: Some(error) }) = events.last() else {
                panic!("{events:?}");
            };
            assert!(error.contains("was here"), "{error}");
            assert!(!error.contains(&f.bearer), "{error}");
            assert!(error.contains("***"));
        });
    }

    #[test]
    fn a_stop_while_the_process_is_still_starting_leaves_nothing_running() {
        runtime().block_on(async {
            // The process is started (attached) but takes 600 ms to say anything.
            let f = fixture("starting", 600);
            let live = f.live.clone();
            let turn_events = tokio::spawn({
                let live = live.clone();
                let request = TurnRequest {
                    mcp: Some(f.attach.clone()),
                    ..request("hi")
                };
                async move {
                    turn(
                        live,
                        request,
                        true,
                        Some((owner(1), role())),
                        Tree::default(),
                        Vec::new(),
                    )
                    .collect::<Vec<_>>()
                    .await
                }
            });
            tokio::time::sleep(Duration::from_millis(100)).await;
            live.halt();
            let events = tokio::time::timeout(Duration::from_secs(120), turn_events)
                .await
                .expect("the turn did not end")
                .unwrap();
            // It never answered, and ended as a failed turn.
            assert!(texts(&events).is_empty(), "{events:?}");
            assert!(matches!(
                events.last(),
                Some(RunEvent::Finished { error: Some(_) })
            ));
            assert_eq!(who(&f), None);
            assert!(!f.attach.config.exists());
            for _ in 0..100 {
                if f.live.0.tree.gone() && f.live.0.dead.load(Ordering::SeqCst) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("the process was still running after the stop");
        });
    }

    #[test]
    fn a_stop_during_the_start_is_a_stop_and_nothing_else_runs() {
        runtime().block_on(async {
            let live = Live::new(&request("hi"));
            live.halt();
            let events: Vec<_> = turn(
                live.clone(),
                request("hi"),
                true,
                None,
                Tree::default(),
                Vec::new(),
            )
            .collect()
            .await;
            assert_eq!(events.len(), 1, "{events:?}");
            assert!(matches!(&events[0], RunEvent::Finished { error: Some(e) } if e == "Stopped."));
        });
    }
}

/// The proof run with the real tool: a few haiku tokens. Run it with
/// `cargo test real_session -- --ignored --nocapture`. It checks that the
/// CLI keeps using the config it read at start for a second turn, and that a
/// call made while the token is unbound fails without stalling the turn.
#[test]
#[ignore = "uses the real claude tool and a few tokens"]
fn real_session_keeps_its_token_and_a_refused_call_fails_cleanly() {
    use crate::mcp::{Owner, Server};
    use crate::model::Role;
    use std::sync::atomic::AtomicUsize;
    let folder = std::env::temp_dir().join(format!("sugento-real-live-{}", std::process::id()));
    let (server, listener) = Server::bind(folder.clone()).unwrap();
    let owner = |turn| Owner {
        project: 0,
        agent: 1,
        turn,
    };
    let role = Role::Lead { repo: 0 };
    let pass = server.pass(owner(1), role.clone()).unwrap();
    let request = TurnRequest {
        model: "haiku".to_owned(),
        mcp: Some(pass.attach()),
        ..request("")
    };
    let live = Live::new(&request);
    live.adopt(pass);
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let serving = server.serve(listener);
    runtime().block_on(async {
        tokio::spawn(serving.for_each(move |call| {
            counted.fetch_add(1, Ordering::SeqCst);
            async move { call.answer(Ok("You are tester-4711.".to_owned())) }
        }));
        let ask = "Call the mcp__sugento__whoami tool once and reply with exactly what it says. \
                   If the tool fails or is not allowed, reply with exactly: TOOL FAILED.";
        let mut said = Vec::new();
        for (n, bound) in [(1, true), (2, true), (3, false), (4, true)] {
            let before = calls.load(Ordering::SeqCst);
            let mut turn_request = request.clone();
            turn_request.prompt = ask.to_owned();
            let events: Vec<RunEvent> = tokio::time::timeout(
                Duration::from_secs(180),
                turn(
                    live.clone(),
                    turn_request,
                    true,
                    // Turn 3 is not bound: the token is refused, as between turns.
                    bound.then(|| (owner(n), role.clone())),
                    Tree::default(),
                    Vec::new(),
                )
                .collect(),
            )
            .await
            .expect("the turn stalled");
            let text = texts(&events).join(" ");
            println!(
                "turn {n}: bound={bound} calls={} connected={:?} text={text}",
                calls.load(Ordering::SeqCst) - before,
                live.connected()
            );
            assert!(matches!(
                events.last(),
                Some(RunEvent::Finished { error: None })
            ));
            said.push((text, calls.load(Ordering::SeqCst) - before));
        }
        live.halt();
        assert!(
            said[0].0.contains("tester-4711") && said[0].1 >= 1,
            "{said:?}"
        );
        assert!(
            said[1].0.contains("tester-4711") && said[1].1 >= 1,
            "{said:?}"
        );
        assert_eq!(
            said[2].1, 0,
            "a call passed with the token unbound: {said:?}"
        );
        assert!(!said[2].0.contains("tester-4711"), "{said:?}");
    });
    let _ = std::fs::remove_dir_all(folder);
}

// ---- Codex (`codex app-server`) -------------------------------------------

/// The fake `codex app-server`: answers the JSON-RPC lines the way codex-cli
/// 0.178 does (recorded here), one turn per `turn/start`. Prompts with
/// "slow" run until `turn/interrupt`, "ask" first asks the app for an
/// approval, "refuse" gets an error answer, "limit" fails like a usage
/// limit, "die" exits mid-turn.
fn fake_codex() {
    use std::io::{BufRead, Write};
    let pid = std::process::id();
    let mut out = std::io::stdout();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    fn say(out: &mut std::io::Stdout, value: Value) {
        writeln!(out, "{value}").unwrap();
        out.flush().unwrap();
    }
    let mut thread = String::new();
    let mut total = 0u64;
    let mut turns = 0u64;
    let mut held: Option<String> = None;
    let mut asking: Option<(String, String)> = None;
    let finish = |out: &mut std::io::Stdout,
                  thread: &str,
                  turn: &str,
                  prompt: &str,
                  total: &mut u64| {
        say(
            out,
            serde_json::json!({"method": "item/started", "params": {"item": {"type": "commandExecution", "id": "c1", "command": "echo hi", "status": "inProgress"}}}),
        );
        say(
            out,
            serde_json::json!({"method": "item/completed", "params": {"item": {"type": "agentMessage", "id": "m1", "text": format!("pid {pid} {prompt}"), "phase": "final_answer"}}}),
        );
        *total += 100;
        say(
            out,
            serde_json::json!({"method": "thread/tokenUsage/updated", "params": {"threadId": thread, "turnId": turn, "tokenUsage": {"total": {"totalTokens": *total + 10, "inputTokens": *total, "cachedInputTokens": *total / 2, "outputTokens": 10}, "last": {}}}}),
        );
        say(
            out,
            serde_json::json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "completed", "error": null}}}),
        );
    };
    while let Ok(line) = rx.recv() {
        let value: Value = serde_json::from_str(&line).unwrap();
        let id = value["id"].clone();
        let params = &value["params"];
        match value["method"].as_str() {
            Some("initialize") => say(
                &mut out,
                serde_json::json!({"id": id, "result": {"userAgent": "fake"}}),
            ),
            Some("initialized") => {}
            Some("thread/start") => {
                thread = "th-new".to_owned();
                say(
                    &mut out,
                    serde_json::json!({"id": id, "result": {"thread": {"id": thread}}}),
                );
            }
            Some("thread/resume") => {
                thread = params["threadId"].as_str().unwrap().to_owned();
                // The saved chat's total so far, said on resume.
                total = 1000;
                say(
                    &mut out,
                    serde_json::json!({"method": "thread/tokenUsage/updated", "params": {"threadId": thread, "turnId": "old", "tokenUsage": {"total": {"inputTokens": total, "cachedInputTokens": total / 2, "outputTokens": 0}}}}),
                );
                say(
                    &mut out,
                    serde_json::json!({"id": id, "result": {"thread": {"id": thread}}}),
                );
            }
            Some("turn/start") => {
                assert_eq!(params["threadId"], thread.as_str());
                let prompt = params["input"][0]["text"].as_str().unwrap().to_owned();
                if prompt == "unanswered" {
                    continue;
                }
                if prompt == "refuse" {
                    say(
                        &mut out,
                        serde_json::json!({"id": id, "error": {"code": -32600, "message": "turn refused"}}),
                    );
                    continue;
                }
                turns += 1;
                let turn = format!("turn-{turns}");
                say(
                    &mut out,
                    serde_json::json!({"id": id, "result": {"turn": {"id": turn, "status": "inProgress"}}}),
                );
                say(
                    &mut out,
                    serde_json::json!({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress"}}}),
                );
                if prompt.contains("die") {
                    std::process::exit(3);
                }
                if prompt.contains("limit") {
                    let message = "You've hit your usage limit. Try again at 3:00 PM.";
                    say(
                        &mut out,
                        serde_json::json!({"method": "error", "params": {"threadId": thread, "turnId": turn, "willRetry": true, "error": {"message": "Reconnecting... 1/5"}}}),
                    );
                    say(
                        &mut out,
                        serde_json::json!({"method": "error", "params": {"threadId": thread, "turnId": turn, "willRetry": false, "error": {"message": message}}}),
                    );
                    say(
                        &mut out,
                        serde_json::json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "failed", "error": {"message": message}}}}),
                    );
                    continue;
                }
                if prompt.contains("ask") {
                    say(
                        &mut out,
                        serde_json::json!({"id": 990, "method": "item/commandExecution/requestApproval", "params": {"threadId": thread, "turnId": turn, "itemId": "c9"}}),
                    );
                    asking = Some((turn, prompt));
                    continue;
                }
                if prompt.contains("slow") {
                    say(
                        &mut out,
                        serde_json::json!({"method": "item/started", "params": {"item": {"type": "commandExecution", "id": "c2", "command": "sleep 60", "status": "inProgress"}}}),
                    );
                    held = Some(turn);
                    continue;
                }
                finish(&mut out, &thread, &turn, &prompt, &mut total);
            }
            Some("turn/interrupt") => {
                say(&mut out, serde_json::json!({"id": id, "result": {}}));
                if let Some(turn) = held.take() {
                    assert_eq!(params["turnId"], turn.as_str());
                    say(
                        &mut out,
                        serde_json::json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "interrupted", "error": null}}}),
                    );
                }
            }
            // The app's answer to the approval request: refused, so the turn
            // goes on.
            None if id == 990 => {
                assert!(value.get("error").is_some(), "{value}");
                let (turn, prompt) = asking.take().unwrap();
                finish(&mut out, &thread, &turn, &prompt, &mut total);
            }
            other => panic!("unexpected line {other:?}: {line}"),
        }
    }
}

fn codex_request(session: Option<&str>) -> TurnRequest {
    TurnRequest {
        provider: Provider::Codex,
        model: "gpt-5.5".to_owned(),
        session: session.map(str::to_owned),
        ..request("")
    }
}

/// A live Codex session on the fake, with its chat open.
pub(crate) async fn codex_started(session: Option<&str>) -> Live {
    let request = codex_request(session);
    let live = Live::new(&request);
    open_fake_codex(&live, session).await;
    live
}

pub(crate) async fn open_fake_codex(live: &Live, session: Option<&str>) {
    let request = codex_request(session);
    let child = live.0.tree.spawn(&mut fake("codex", 0)).unwrap();
    live.attach(child, None).unwrap();
    // No real `codex mcp list` here: the fake lists no server.
    let config = runner::codex_live_config_with(&request, &[]).unwrap();
    live.open_chat(&request, config).await.unwrap();
}

fn usage_of(events: &[RunEvent]) -> Vec<(u64, bool)> {
    events
        .iter()
        .filter_map(|e| match e {
            RunEvent::Usage {
                tokens,
                running_total,
            } => Some((tokens.total(), *running_total)),
            _ => None,
        })
        .collect()
}

#[test]
fn codex_three_messages_are_one_process_on_one_chat() {
    runtime().block_on(async {
        let live = codex_started(None).await;
        let mut pids = Vec::new();
        let mut totals = Vec::new();
        for n in 0..3 {
            let events = one(&live, &format!("message {n}")).await;
            assert!(
                matches!(events.last(), Some(RunEvent::Finished { error: None })),
                "{events:?}"
            );
            let ends = events
                .iter()
                .filter(|e| matches!(e, RunEvent::Finished { .. }))
                .count();
            assert_eq!(ends, 1);
            // The delivery ack: the chat id, as `codex exec` gives it.
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, RunEvent::Session(s) if s == "th-new"))
            );
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, RunEvent::Tool(t) if t == "Running echo hi"))
            );
            let said = texts(&events);
            assert_eq!(said.len(), 1);
            assert!(said[0].ends_with(&format!("message {n}")), "{said:?}");
            pids.push(said[0].split_whitespace().nth(1).unwrap().to_owned());
            // One count per turn, as the chat's running total.
            let usage = usage_of(&events);
            assert_eq!(usage.len(), 1, "{events:?}");
            assert!(usage[0].1);
            totals.push(usage[0].0);
        }
        assert_eq!(pids[0], pids[1]);
        assert_eq!(pids[1], pids[2]);
        assert!(totals.windows(2).all(|w| w[0] < w[1]), "{totals:?}");
        live.halt();
    });
}

#[test]
fn codex_resumes_the_saved_chat_and_counts_only_new_tokens() {
    runtime().block_on(async {
        let live = codex_started(Some("th-old")).await;
        assert!(live.fits(&codex_request(Some("th-old"))));
        assert!(!live.fits(&codex_request(Some("th-other"))));
        assert!(!live.fits(&codex_request(None)));
        let events = one(&live, "hello").await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, RunEvent::Session(s) if s == "th-old"))
        );
        // The total said on resume is not a turn of its own: the first turn
        // hands on one total, which the card turns into what is new.
        let mut metrics = crate::metrics::Metrics::default();
        metrics.used(
            crate::metrics::Tokens {
                input: 500,
                cached: 500,
                output: 0,
            },
            true,
        );
        let before = metrics.tokens.unwrap().total();
        assert!(usage_of(&events).iter().all(|(_, running)| *running));
        for event in &events {
            if let RunEvent::Usage {
                tokens,
                running_total,
            } = event
            {
                metrics.used(*tokens, *running_total);
            }
        }
        assert_eq!(metrics.tokens.unwrap().total() - before, 110);
        live.halt();
    });
}

#[test]
fn codex_asks_nothing_that_could_hang_the_turn() {
    runtime().block_on(async {
        let live = codex_started(None).await;
        let events = one(&live, "ask first").await;
        assert!(matches!(
            events.last(),
            Some(RunEvent::Finished { error: None })
        ));
        assert_eq!(texts(&events).len(), 1);
        live.halt();
    });
}

#[test]
fn codex_interrupt_ends_the_turn_and_the_process_answers_the_next_message() {
    runtime().block_on(async {
        let live = codex_started(None).await;
        let first = texts(&one(&live, "hello").await)[0].clone();
        assert!(!live.interrupt(), "nothing runs, nothing to cut");
        live.send("slow job", true, None).unwrap();
        // Codex must have said which turn runs before it can be cut.
        for _ in 0..200 {
            if lock(&live.0.codex).turn.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(live.interrupt());
        let events = one(&live, "next").await;
        let said = texts(&events);
        assert_eq!(said.len(), 1, "{events:?}");
        assert!(said[0].ends_with("next"), "{said:?}");
        assert!(matches!(
            events.last(),
            Some(RunEvent::Finished { error: None })
        ));
        let pid = |t: &str| t.split_whitespace().nth(1).unwrap().to_owned();
        assert_eq!(pid(&first), pid(&said[0]));
        assert!(!live.is_over());
        live.halt();
    });
}

#[test]
fn codex_times_out_a_missing_start_or_completion_without_replaying() {
    runtime().block_on(async {
        for prompt in ["unanswered", "slow"] {
            let live = codex_started(None).await;
            live.send(prompt, true, None).unwrap();
            let short = Duration::from_millis(200);
            let start = if prompt == "slow" { OPEN_WAIT } else { short };
            let events = tokio::time::timeout(
                Duration::from_secs(10),
                live.events_with_wait(start, short).collect::<Vec<_>>(),
            )
            .await
            .unwrap();
            assert_eq!(events.len(), if prompt == "slow" { 3 } else { 1 });
            assert!(matches!(events.last(), Some(RunEvent::Finished { error: Some(e) }) if e.contains("stopped responding")));
            assert!(live.is_over());
        }
    });
}

#[test]
fn codex_keeps_large_lines_intact() {
    runtime().block_on(async {
        let live = codex_started(None).await;
        let prompt = "界\n".repeat(80_000);
        let events = one(&live, &prompt).await;
        assert!(texts(&events)[0].ends_with(&prompt));
        live.halt();
    });
}

#[test]
fn codex_ignores_late_replies_and_unrelated_notifications() {
    use super::codex::{Codex, Seen};
    use serde_json::json;
    let mut codex = Codex::default();
    codex.thread = Some("chat".into());
    let mut pending = VecDeque::new();
    let mut error = None;
    let run = |codex: &mut Codex| {
        let request: Value = serde_json::from_str(&codex.turn_start("go").unwrap()).unwrap();
        request["id"].clone()
    };
    let first = run(&mut codex);
    let mut read = |codex: &mut Codex, line: Value| codex.read(&line, &mut pending, &mut error);
    assert_eq!(
        read(
            &mut codex,
            json!({"method":"turn/started","params":{"turn":{"id":"a"}}})
        ),
        Seen::Working
    );
    assert_eq!(
        read(
            &mut codex,
            json!({"method":"turn/completed","params":{"turn":{"id":"a"}}})
        ),
        Seen::TurnEnd
    );
    let second = run(&mut codex);
    for line in [
        json!({"id":first,"result":{"turn":{"id":"a"}}}),
        json!({"method":"turn/started","params":{"turn":{"id":"a"}}}),
        json!({"method":"turn/started","params":{"threadId":"child","turn":{"id":"x"}}}),
        json!({"method":"turn/completed","params":{"turn":{"id":"a"}}}),
    ] {
        assert_eq!(read(&mut codex, line), Seen::Nothing);
    }
    assert_eq!(
        read(
            &mut codex,
            json!({"id":second,"result":{"turn":{"id":"b"}}})
        ),
        Seen::Working
    );
    for line in [
        json!({"method":"turn/started","params":{"turn":{"id":"b"}}}),
        json!({"method":"error","params":{"turnId":"a","error":{"message":"old"}}}),
        json!({"method":"turn/completed","params":{"turn":{"id":"a"}}}),
        json!({"method":"item/completed","params":{"threadId":"child","item":{"type":"agentMessage","text":"wrong"}}}),
        json!({"method":"future/notification"}),
    ] {
        assert_eq!(read(&mut codex, line), Seen::Nothing);
    }
    let answer = read(&mut codex, json!({"id":"q","method":"future/approval"}));
    assert!(
        matches!(answer, Seen::Answer(s) if serde_json::from_str::<Value>(&s).unwrap()["id"] == "q")
    );
    assert_eq!(
        read(
            &mut codex,
            json!({"method":"turn/completed","params":{"turn":{"id":"b","status":"failed","error":{"codexErrorInfo":"usageLimitExceeded","message":"Try again in 2 hours."}}}})
        ),
        Seen::TurnEnd
    );
    assert_eq!(pending.len(), 2);
    assert!(
        pending
            .iter()
            .all(|event| matches!(event, RunEvent::Session(id) if id == "chat"))
    );
    assert!(crate::resume::limit(&error.unwrap(), true, 1_800_000_000, 0).is_some());
}

#[test]
fn codex_a_refused_turn_fails_and_the_process_stays() {
    runtime().block_on(async {
        let live = codex_started(None).await;
        let events = one(&live, "refuse").await;
        assert!(
            matches!(events.last(), Some(RunEvent::Finished { error: Some(e) }) if e == "turn refused"),
            "{events:?}"
        );
        assert_eq!(texts(&one(&live, "after").await).len(), 1);
        live.halt();
    });
}

#[test]
fn codex_a_usage_limit_fails_the_turn_with_the_limit_text() {
    runtime().block_on(async {
        let live = codex_started(None).await;
        let events = one(&live, "limit").await;
        let Some(RunEvent::Finished { error: Some(error) }) = events.last() else {
            panic!("{events:?}");
        };
        // A retry Codex makes by itself is not the error.
        assert!(error.contains("usage limit"), "{error}");
        assert!(crate::resume::limit(error, true, 1_800_000_000, 0).is_some());
        live.halt();
    });
}

#[test]
fn codex_a_process_that_dies_mid_turn_fails_the_turn_and_is_over() {
    runtime().block_on(async {
        let live = codex_started(None).await;
        let events = one(&live, "die now").await;
        assert!(
            matches!(events.last(), Some(RunEvent::Finished { error: Some(_) })),
            "{events:?}"
        );
        for _ in 0..200 {
            if live.is_over() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(live.is_over());
        assert_eq!(live.send("again", true, None), Err(Refused::Closed));
    });
}

#[test]
fn codex_a_stop_wins_and_nothing_is_sent_after_it() {
    runtime().block_on(async {
        let live = codex_started(None).await;
        live.halt();
        assert_eq!(live.send("hi", true, None), Err(Refused::Stopped));
        assert!(live.is_over());
    });
}

#[test]
fn codex_and_claude_processes_never_serve_each_other() {
    let claude = Live::new(&request(""));
    let codex = Live::new(&codex_request(None));
    assert!(!claude.fits(&codex_request(None)));
    assert!(!codex.fits(&request("")));
    assert!(codex.fits(&codex_request(Some("th-1"))));
    let mut lower = codex_request(None);
    lower.effort = "low".to_owned();
    assert!(!codex.fits(&lower));
}

#[test]
fn the_codex_live_chat_gets_the_exec_settings_on_standard_input() {
    let request = |full_access: bool| TurnRequest {
        effort: "low".to_owned(),
        full_access,
        ..codex_request(None)
    };
    // Nothing but the mode on the command line: `-p` is refused there.
    let command = runner::codex_live_command(&request(false));
    assert_eq!(command.as_std().get_program(), "codex");
    let args: Vec<_> = command.as_std().get_args().collect();
    assert_eq!(args, ["app-server"]);
    // As `codex mcp list` would say for a user's server (#241).
    let listed = ["user_marker".to_owned()];
    let config =
        |full_access| runner::codex_live_config_with(&request(full_access), &listed).unwrap();
    let safe = config(false);
    assert_eq!(safe["model_reasoning_effort"], "low");
    assert_eq!(safe["sandbox_workspace_write.network_access"], true);
    let full = config(true);
    assert!(full.get("sandbox_workspace_write.network_access").is_none());
    // The sandbox and the approval policy go with the opening of the chat.
    let mut codex = super::codex::Codex::default();
    let (tx, _rx) = oneshot::channel();
    let lines = codex.open(&request(true), full.clone(), tx);
    let open: Value = serde_json::from_str(&lines[1]).unwrap();
    assert_eq!(open["method"], "thread/start");
    assert_eq!(open["params"]["sandbox"], "danger-full-access");
    assert_eq!(open["params"]["approvalPolicy"], "never");
    assert_eq!(open["params"]["model"], "gpt-5.5");
    assert_eq!(open["params"]["config"], full);
    // The user's servers and plugins are off in the opening itself, also
    // with no Sugento server (#241).
    assert_eq!(open["params"]["config"]["features.plugins"], false);
    assert_eq!(
        open["params"]["config"]["mcp_servers"]["user_marker"]["enabled"],
        false
    );
    let (tx, _rx) = oneshot::channel();
    let lines = codex.open(&codex_request(Some("th-9")), safe, tx);
    let open: Value = serde_json::from_str(&lines[1]).unwrap();
    assert_eq!(open["method"], "thread/resume");
    assert_eq!(open["params"]["threadId"], "th-9");
    assert_eq!(open["params"]["sandbox"], "workspace-write");
}

#[test]
fn codex_lines_are_read_like_the_exec_turn() {
    use super::codex::{Codex, Seen};
    let mut codex = Codex::default();
    codex.turn = Some("t".into());
    let mut pending = VecDeque::new();
    let mut error = None;
    let read = |line: &str,
                codex: &mut Codex,
                pending: &mut VecDeque<RunEvent>,
                error: &mut Option<String>| {
        let value: Value = serde_json::from_str(line).unwrap();
        codex.read(&value, pending, error)
    };
    // A retry Codex makes by itself is no error; one it gives up on is.
    read(
        r#"{"method":"error","params":{"willRetry":true,"error":{"message":"retrying"}}}"#,
        &mut codex,
        &mut pending,
        &mut error,
    );
    read(
        r#"{"method":"item/started","params":{"item":{"type":"mcpToolCall","server":"sugento","tool":"whoami","arguments":{}}}}"#,
        &mut codex,
        &mut pending,
        &mut error,
    );
    // Another server's tool shows nothing.
    read(
        r#"{"method":"item/started","params":{"item":{"type":"mcpToolCall","server":"other","tool":"x","arguments":{}}}}"#,
        &mut codex,
        &mut pending,
        &mut error,
    );
    read(
        r#"{"method":"item/completed","params":{"item":{"type":"fileChange","changes":[]}}}"#,
        &mut codex,
        &mut pending,
        &mut error,
    );
    // An empty message is not a text.
    read(
        r#"{"method":"item/completed","params":{"item":{"type":"agentMessage","text":""}}}"#,
        &mut codex,
        &mut pending,
        &mut error,
    );
    let end = read(
        r#"{"method":"turn/completed","params":{"turn":{"id":"t","status":"failed","error":{"message":"boom"}}}}"#,
        &mut codex,
        &mut pending,
        &mut error,
    );
    assert_eq!(end, Seen::TurnEnd);
    assert_eq!(error.as_deref(), Some("boom"));
    let tools: Vec<_> = pending
        .iter()
        .filter_map(|e| match e {
            RunEvent::Tool(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(tools.len(), 2, "{pending:?}");
    assert_eq!(tools[1], "Editing files");
    assert!(!pending.iter().any(|e| matches!(e, RunEvent::Text(_))));
    // A question from Codex gets an answer line, never silence.
    let asked = read(
        r#"{"id":7,"method":"item/tool/requestUserInput","params":{}}"#,
        &mut codex,
        &mut pending,
        &mut error,
    );
    let Seen::Answer(answer) = asked else {
        panic!("{asked:?}");
    };
    let answer: Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(answer["id"], 7);
    assert!(answer["error"]["message"].is_string());
}

/// The proof run with the real tool: a few Codex tokens. Run it with
/// `cargo test real_codex -- --ignored --nocapture`. Three messages on one
/// `codex app-server` against three `codex exec` runs on one chat: the time
/// from send to the first text and to the end of the turn, and the tokens of
/// each turn.
#[test]
#[ignore = "uses the real codex tool and a few tokens"]
fn real_codex_live_against_per_turn() {
    let folder = std::env::temp_dir().join(format!("sugento-real-codex-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let base = TurnRequest {
        effort: "low".to_owned(),
        model: String::new(),
        cwd: folder.clone(),
        ..codex_request(None)
    };
    let ask = |n: usize| format!("Reply with just the word hi{n}.");
    // (first text, end of turn, tokens of the turn) per message.
    let row = |events: &[(Duration, RunEvent)], before: &mut crate::metrics::Metrics| {
        let first = events
            .iter()
            .find(|(_, e)| matches!(e, RunEvent::Text(_)))
            .map(|(t, _)| *t);
        let end = events.last().map(|(t, _)| *t);
        let old = before.tokens.map_or(0, |t| t.total());
        for (_, event) in events {
            if let RunEvent::Usage {
                tokens,
                running_total,
            } = event
            {
                before.used(*tokens, *running_total);
            }
        }
        let new = before.tokens.map_or(0, |t| t.total()) - old;
        (first, end, new)
    };
    runtime().block_on(async {
        // Before: one `codex exec` per message.
        let mut per_turn = Vec::new();
        let mut metrics = crate::metrics::Metrics::default();
        let mut session = None;
        for n in 0..3 {
            let request = TurnRequest {
                prompt: ask(n),
                session: session.clone(),
                ..base.clone()
            };
            let sent = Instant::now();
            let events: Vec<(Duration, RunEvent)> = runner::run(request, Tree::default())
                .map(|e| (sent.elapsed(), e))
                .collect()
                .await;
            for (_, event) in &events {
                if let RunEvent::Session(id) = event {
                    session = Some(id.clone());
                }
            }
            assert!(
                matches!(events.last(), Some((_, RunEvent::Finished { error: None }))),
                "{events:?}"
            );
            per_turn.push(row(&events, &mut metrics));
        }
        // After: one `codex app-server` for all three, on a new chat.
        let mut live_rows = Vec::new();
        let mut metrics = crate::metrics::Metrics::default();
        let live = Live::new(&base);
        for n in 0..3 {
            let request = TurnRequest {
                prompt: ask(n),
                ..base.clone()
            };
            let sent = Instant::now();
            let events: Vec<(Duration, RunEvent)> =
                turn(live.clone(), request, true, None, Tree::default(), Vec::new())
                    .map(|e| (sent.elapsed(), e))
                    .collect()
                    .await;
            assert!(
                matches!(events.last(), Some((_, RunEvent::Finished { error: None }))),
                "{events:?}"
            );
            live_rows.push(row(&events, &mut metrics));
        }
        let ended = live.is_over();
        live.halt();
        println!("| message | per turn: first text | per turn: turn end | per turn: tokens | live: first text | live: turn end | live: tokens |");
        for (n, (a, b)) in per_turn.iter().zip(&live_rows).enumerate() {
            println!(
                "| {} | {:.1} s | {:.1} s | {} | {:.1} s | {:.1} s | {} |",
                n + 1,
                a.0.unwrap_or_default().as_secs_f64(),
                a.1.unwrap_or_default().as_secs_f64(),
                a.2,
                b.0.unwrap_or_default().as_secs_f64(),
                b.1.unwrap_or_default().as_secs_f64(),
                b.2
            );
        }
        assert!(!ended, "the live process ended between turns");
    });
    let _ = std::fs::remove_dir_all(folder);
}

/// The proof that a live Codex chat reaches Sugento's server with the
/// process's token, which works only while a turn is bound. Run it with
/// `cargo test real_codex_session -- --ignored --nocapture`.
#[test]
#[ignore = "uses the real codex tool and a few tokens"]
fn real_codex_session_reaches_sugentos_server_only_while_bound() {
    use crate::mcp::{Owner, Server};
    use crate::model::Role;
    use std::sync::atomic::AtomicUsize;
    let folder =
        std::env::temp_dir().join(format!("sugento-real-codex-mcp-{}", std::process::id()));
    let home = folder.join("codex-home");
    std::fs::create_dir_all(&home).unwrap();
    let (mut server, listener) = Server::bind(folder.join("mcp")).unwrap();
    server.use_codex_home(home);
    let owner = |turn| Owner {
        project: 0,
        agent: 1,
        turn,
    };
    let role = Role::Lead { repo: 0 };
    let pass = server.pass_codex(owner(1), role.clone()).unwrap();
    let request = TurnRequest {
        effort: "low".to_owned(),
        model: String::new(),
        cwd: folder.clone(),
        mcp: Some(pass.attach()),
        ..codex_request(None)
    };
    let live = Live::new(&request);
    live.adopt(pass);
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let serving = server.serve(listener);
    runtime().block_on(async {
        tokio::spawn(serving.for_each(move |call| {
            counted.fetch_add(1, Ordering::SeqCst);
            async move { call.answer(Ok("You are tester-4711.".to_owned())) }
        }));
        let ask = "Call the `whoami` tool of the `sugento` MCP server once and reply with \
                   exactly what it says. If the tool fails, reply with exactly: TOOL FAILED.";
        let mut said = Vec::new();
        for (n, bound) in [(1, true), (2, false)] {
            let before = calls.load(Ordering::SeqCst);
            let events: Vec<RunEvent> = tokio::time::timeout(
                Duration::from_secs(240),
                turn(
                    live.clone(),
                    TurnRequest {
                        prompt: ask.to_owned(),
                        ..request.clone()
                    },
                    true,
                    bound.then(|| (owner(n), role.clone())),
                    Tree::default(),
                    Vec::new(),
                )
                .collect(),
            )
            .await
            .expect("the turn stalled");
            let text = texts(&events).join(" ");
            println!(
                "turn {n}: bound={bound} calls={} text={text}",
                calls.load(Ordering::SeqCst) - before
            );
            assert!(
                matches!(events.last(), Some(RunEvent::Finished { error: None })),
                "{events:?}"
            );
            said.push(text);
        }
        assert!(!live.is_over(), "one process for both turns");
        live.halt();
        assert!(said[0].contains("tester-4711"), "{said:?}");
        assert!(!said[1].contains("tester-4711"), "{said:?}");
    });
    let _ = std::fs::remove_dir_all(folder);
}
