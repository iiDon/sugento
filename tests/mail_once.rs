//! A message written but not yet delivered survives a HARD kill of the app
//! (the process is killed, nothing closes cleanly) and arrives exactly once
//! after the next start: not zero times, not twice. Uses the debug-only
//! `--mail-once` switch (src/smoke.rs) with a temp data folder and no agent
//! program. Debug builds only: the switch does not exist in a release build.
//!
//! Two kill points. `write-stored`: the action is saved, nothing is carried
//! out yet. `write-applied`: the action was carried out and cleared. Taking
//! the action out, carrying it out and saving it are one save, so there is no
//! disk state in between: the file holds either the first or the second.

#![cfg(debug_assertions)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// A child that is killed when this goes away, also after a failed assert.
struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(phase: &str, kind: &str, home: &std::path::Path) -> Guard {
    Guard(
        Command::new(env!("CARGO_BIN_EXE_sugento"))
            .args(["--mail-once", phase, kind])
            .arg(home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

/// The first line the child prints; fails after a minute instead of hanging.
fn read_line(child: &mut Guard) -> String {
    let out = child.0.stdout.take().unwrap();
    let (send, got) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(out).read_line(&mut line);
        let _ = send.send(line.trim().to_owned());
    });
    got.recv_timeout(Duration::from_secs(60))
        .expect("no line from the app in 60 seconds")
}

fn once_after_a_hard_kill(kind: &str, phase: &str) {
    let home = std::env::temp_dir().join(format!(
        "sugento-mail-once-{kind}-{phase}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&home);
    let mut writer = run(phase, kind, &home);
    let expected = match phase {
        "write-stored" => "stored pending=1 delivered=0",
        _ => "stored pending=0 delivered=1",
    };
    assert_eq!(read_line(&mut writer), expected);
    // The process dies here, with no clean close.
    writer.0.kill().unwrap();
    writer.0.wait().unwrap();
    // Every start finds the message exactly once: a lost one fails here too.
    // Handed to the agent so far. At each start the message is in the chat once,
    // and waiting or handed over exactly once in total: never lost, never twice.
    let mut handed = 0;
    for start in 1..=3 {
        let mut reader = run("read", kind, &home);
        let line = read_line(&mut reader);
        assert!(reader.0.wait().unwrap().success());
        let [entries, waiting, now, _left] = numbers(&line)[..] else {
            panic!("{kind} {phase} start {start}: {line}");
        };
        let at = format!("{kind} {phase} start {start}: {line}");
        assert_eq!(entries, 1, "{at}");
        assert_eq!(waiting + handed, 1, "{at}");
        handed += now;
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_tell_cut_before_it_was_carried_out_arrives_once() {
    once_after_a_hard_kill("tell", "write-stored");
}

#[test]
fn a_tell_cut_after_it_was_carried_out_arrives_once() {
    once_after_a_hard_kill("tell", "write-applied");
}

#[test]
fn mail_cut_before_it_was_carried_out_arrives_once() {
    once_after_a_hard_kill("mail", "write-stored");
}

#[test]
fn mail_cut_after_it_was_carried_out_arrives_once() {
    once_after_a_hard_kill("mail", "write-applied");
}

/// The numbers a start printed: `seen entries=E in_prompt=P handed=H queued=Q`.
fn numbers(line: &str) -> Vec<u32> {
    line.split_whitespace()
        .skip(1)
        .map(|part| part.split('=').nth(1).unwrap().parse().unwrap())
        .collect()
}

#[test]
fn the_switch_refuses_real_data_folders_and_other_names() {
    let temp = std::env::temp_dir();
    let mut refused = vec![
        temp.join("other-name"),
        temp.join("x").join("sugento-mail-once-nested"),
        temp.join("sugento-mail-once-a").join("..").join("other"),
        temp.join("..").join("sugento-mail-once-up"),
    ];
    if let Some(config) = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME")) {
        let config = std::path::PathBuf::from(config);
        refused.push(config.join("Sugento"));
        refused.push(config.join("Sugento-dev"));
    }
    for folder in refused {
        let existed = folder.exists();
        let out = Command::new(env!("CARGO_BIN_EXE_sugento"))
            .args(["--mail-once", "read", "tell"])
            .arg(&folder)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{}", folder.display());
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("mail-once: error"),
            "{}: {text}",
            folder.display()
        );
        // Nothing was made or written there.
        assert_eq!(folder.exists(), existed, "{}", folder.display());
    }
}

/// A link (a junction on Windows, which needs no rights) named like a test
/// folder, pointing at another temp folder that stands in for a real one.
#[test]
fn the_switch_refuses_a_link_to_another_folder() {
    let temp = std::env::temp_dir();
    let id = std::process::id();
    let stand_in = temp.join(format!("sugento-stand-in-{id}"));
    let link = temp.join(format!("sugento-mail-once-link-{id}"));
    let _ = std::fs::remove_dir_all(&stand_in);
    let _ = std::fs::remove_dir_all(&link);
    std::fs::create_dir_all(&stand_in).unwrap();
    #[cfg(windows)]
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&stand_in)
        .output()
        .unwrap()
        .status
        .success();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&stand_in, &link).is_ok();
    assert!(made, "could not make the link");
    let out = Command::new(env!("CARGO_BIN_EXE_sugento"))
        .args(["--mail-once", "write-stored", "tell"])
        .arg(&link)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    // Removes only the link itself, never what it points at.
    #[cfg(windows)]
    let _ = std::fs::remove_dir(&link);
    #[cfg(unix)]
    let _ = std::fs::remove_file(&link);
    let left = std::fs::read_dir(&stand_in).unwrap().count();
    let _ = std::fs::remove_dir_all(&stand_in);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stdout).contains("is a link"));
    assert_eq!(left, 0, "something was written through the link");
}
