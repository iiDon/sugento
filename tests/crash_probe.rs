//! The crash records end to end: a debug build crashes on purpose
//! (`--crash-probe`) and must leave its trace in the folder it was given.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn crash(kind: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("sugento-crash-{kind}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_sugento"))
        .args(["--crash-probe", kind])
        .arg(&home)
        .status()
        .unwrap();
    assert!(!status.success(), "the probe did not crash: {status}");
    home
}

/// The file's text once it holds `text`. On Windows the watcher writes
/// just after the app is gone.
fn wait_for(file: &Path, text: &str) -> String {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let found = std::fs::read_to_string(file).unwrap_or_default();
        if found.contains(text) {
            return found;
        }
        assert!(
            Instant::now() < until,
            "{text:?} not in {file:?}: {found:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(windows)]
#[test]
fn an_access_violation_leaves_a_line_an_exit_code_and_a_dump() {
    let home = crash("access");
    wait_for(
        &home.join("exit.log"),
        "process ended: exit code 0xc0000005",
    );
    let line = std::fs::read_to_string(home.join("crash.log")).unwrap();
    assert!(line.starts_with("code=0xc0000005"), "{line}");
    let dumps: Vec<_> = std::fs::read_dir(home.join("crash-dumps"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(dumps.len(), 1, "{dumps:?}");
    assert!(dumps[0].file_name().to_string_lossy().ends_with(".dmp"));
    assert!(dumps[0].metadata().unwrap().len() > 0);
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(windows)]
#[test]
fn a_fast_fail_still_leaves_its_exit_code() {
    let home = crash("abort");
    wait_for(
        &home.join("exit.log"),
        "process ended: exit code 0xc0000409",
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn a_fatal_signal_leaves_a_line() {
    let home = crash("access");
    let line = wait_for(&home.join("crash.log"), "signal=");
    assert!(line.contains(" pid=0x"), "{line}");
    let _ = std::fs::remove_dir_all(&home);
}
