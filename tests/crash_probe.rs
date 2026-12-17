//! The crash records end to end: a debug build crashes on purpose
//! (`--crash-probe`) and must leave its trace in the folder it was given.
#![cfg(debug_assertions)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn test_home(kind: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("sugento-crash-{kind}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    home
}

fn launch(kind: &str, home: &Path) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_sugento"))
        .args(["--demo", "--crash-probe", kind])
        .arg(home)
        .spawn()
        .unwrap()
}

fn wait_for_crash(kind: &str, mut child: std::process::Child) {
    let until = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the {kind} probe did not exit");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(!status.success(), "the probe did not crash: {status}");
    #[cfg(windows)]
    {
        let code = if kind == "abort" {
            0xc0000409
        } else {
            0xc0000005
        };
        assert_eq!(status.code().map(|c| c as u32), Some(code));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(libc::SIGILL));
    }
}

fn crash(kind: &str) -> PathBuf {
    let home = test_home(kind);
    wait_for_crash(kind, launch(kind, &home));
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
fn updater_can_rename_the_running_exe_and_installer_can_replace_it_after_quit() {
    let home = std::env::temp_dir().join(format!("sugento-handover-{}", std::process::id()));
    std::fs::create_dir(&home).unwrap();
    let exe = home.join("sugento.exe");
    let old = home.join("sugento.old");
    std::fs::copy(env!("CARGO_BIN_EXE_sugento"), &exe).unwrap();
    let mut children = Vec::new();
    for kind in ["handover", "handover-copy"] {
        let folder = home.join(kind);
        std::fs::create_dir(&folder).unwrap();
        let child = Command::new(&exe)
            .args(["--demo", "--crash-probe", kind])
            .arg(&folder)
            .spawn()
            .unwrap();
        wait_for(&folder.join("ready"), "ready");
        children.push((child, folder));
    }
    std::fs::rename(&exe, &old).unwrap();
    std::fs::write(&exe, b"new version").unwrap();
    for (mut child, folder) in children {
        std::fs::write(folder.join("renamed"), b"").unwrap();
        assert!(child.wait().unwrap().success());
        assert!(!folder.join("exit.log").exists());
    }
    // The old image can immediately be overwritten, not just renamed.
    std::fs::write(&old, b"replacement").unwrap();
    std::fs::remove_dir_all(home).unwrap();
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

/// #491: a `--demo` run holds no folder lock. Its crash must still leave
/// the line and the dump, and leave the lock owner's `exit.log` alone.
#[cfg(windows)]
#[test]
fn parallel_demos_leave_separate_dumps_and_no_exit_lines() {
    let home = test_home("copy");
    let children = [launch("copy", &home), launch("copy", &home)];
    let pids = children.each_ref().map(|child| child.id());
    for child in children {
        wait_for_crash("copy", child);
    }
    let lines = std::fs::read_to_string(home.join("crash.log")).unwrap();
    assert_eq!(lines.lines().count(), 2);
    for pid in pids {
        assert!(
            lines.lines().any(|line| line.starts_with("code=0xc0000005")
                && line.contains(&format!("pid=0x{pid:08x}"))),
            "{lines}"
        );
        let dump = home
            .join("crash-dumps")
            .join(format!("sugento.exe.{pid}.dmp"));
        assert!(std::fs::read(dump).unwrap().starts_with(b"MDMP"));
    }
    // The watcher writes its exit line just after the app is gone.
    std::thread::sleep(Duration::from_secs(1));
    assert!(!home.join("exit.log").exists());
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
    assert!(
        line.starts_with(&format!("signal={:02} pid=0x", libc::SIGILL)),
        "{line}"
    );
    assert_eq!(line.lines().count(), 1);
    let _ = std::fs::remove_dir_all(&home);
}
