//! A message written but not yet delivered survives a HARD kill of the app
//! (the process is killed, nothing closes cleanly) and arrives once after the
//! next start: not zero times, not twice. Uses the debug-only `--mail-once`
//! switch (src/smoke.rs) with a temp data folder and no agent program. Debug
//! builds only: the switch does not exist in a release build.

#![cfg(debug_assertions)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

fn run(phase: &str, kind: &str, home: &std::path::Path) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_sugento"))
        .args(["--mail-once", phase, kind])
        .arg(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn read_line(child: &mut std::process::Child) -> String {
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    line.trim().to_owned()
}

fn once_after_a_hard_kill(kind: &str, who: &str) {
    let home =
        std::env::temp_dir().join(format!("sugento-mail-once-{kind}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let mut writer = run("write", kind, &home);
    assert_eq!(read_line(&mut writer), "stored");
    // The process dies here, with no clean close.
    writer.kill().unwrap();
    writer.wait().unwrap();
    // Each start finishes the cut-off work; a later start adds nothing.
    for start in 1..=3 {
        let mut reader = run("read", kind, &home);
        let line = read_line(&mut reader);
        assert!(reader.wait().unwrap().success());
        // `entries`: written in the chat once. `queued`: waiting to be read
        // at most once (zero when the first start already handed it over).
        let expected = format!("seen {who} entries=1 queued=");
        assert!(line.starts_with(&expected), "start {start}: {line}");
        let queued: u32 = line[expected.len()..].parse().unwrap();
        assert!(queued <= 1, "start {start}: {line}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_tell_survives_a_hard_kill_and_arrives_once() {
    once_after_a_hard_kill("tell", "chief");
}

#[test]
fn mail_survives_a_hard_kill_and_arrives_once() {
    once_after_a_hard_kill("mail", "lead");
}
