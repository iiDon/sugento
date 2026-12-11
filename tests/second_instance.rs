//! Starts the real app once, then 50 second apps on the same data folder.
//! Each second app must refuse by itself and leave the first one, and the
//! lock and state files, untouched.
//!
//! Needs a window, so it runs on Windows only (Linux CI has no display; macOS
//! is skipped too). The lock file holds the first app's pid and start time, so
//! "identical lock bytes" also means the same process.

#[cfg(windows)]
// Opens a real window, so plain `cargo test` skips it. CI runs it with
// `cargo test --test second_instance -- --ignored`.
#[test]
#[ignore = "opens a real app window; run with --ignored"]
fn fifty_refused_second_instances() {
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    let exe = env!("CARGO_BIN_EXE_sugento");
    let home = std::env::temp_dir().join(format!("sugento-second-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let lock_path = home.join("sugento.lock");
    let state_path = home.join("state.json");

    struct Guard(Child, std::path::PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            // Only the pid this test started.
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    let first = Command::new(exe)
        .env("SUGENTO_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = first.id();
    let mut first = Guard(first, home.clone());

    let until = Instant::now() + Duration::from_secs(30);
    let lock = loop {
        if let Ok(text) = std::fs::read_to_string(&lock_path)
            && text
                .lines()
                .next()
                .and_then(|l| l.trim().parse::<u32>().ok())
                == Some(pid)
            && text.lines().nth(1).is_some()
        {
            break std::fs::read(&lock_path).unwrap();
        }
        assert!(Instant::now() < until, "the lock never named pid {pid}");
        assert!(
            first.0.try_wait().unwrap().is_none(),
            "first app exited early"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    // Let the first app finish starting before the state is recorded.
    std::thread::sleep(Duration::from_secs(2));
    let state = std::fs::read(&state_path).ok();

    for round in 1..=50 {
        let mut second = Command::new(exe)
            .env("SUGENTO_HOME", &home)
            .env("SUGENTO_NO_DIALOG", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = second.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= until {
                let _ = second.kill();
                let _ = second.wait();
                panic!("round {round}: the second app did not exit by itself");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut err = String::new();
        std::io::Read::read_to_string(&mut second.stderr.take().unwrap(), &mut err).unwrap();
        assert!(status.success(), "round {round}: exit {status}\n{err}");
        assert!(
            err.contains("Sugento is already running"),
            "round {round}: no refusal text in stderr:\n{err}"
        );
        assert!(
            first.0.try_wait().unwrap().is_none(),
            "round {round}: the first app (pid {pid}) died\n{err}"
        );
        assert_eq!(
            std::fs::read(&lock_path).unwrap(),
            lock,
            "round {round}: lock changed"
        );
        assert_eq!(
            std::fs::read(&state_path).ok(),
            state,
            "round {round}: state changed"
        );
    }
}

#[cfg(not(windows))]
#[test]
fn fifty_refused_second_instances() {
    eprintln!("skipped: the app needs a window, and CI on Linux has no display");
}
