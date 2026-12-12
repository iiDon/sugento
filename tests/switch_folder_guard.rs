//! A test-only start switch must never reach a data folder it was not given:
//! with APPDATA and friends pointed at an empty stand-in, a switch that does not
//! pass its own folder must panic and leave the stand-in empty.

use std::process::Command;

#[test]
#[cfg(debug_assertions)]
fn a_test_only_switch_without_its_own_folder_never_touches_the_data_folder() {
    let fake = std::env::temp_dir().join(format!("sugento-switch-guard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&fake);
    std::fs::create_dir_all(&fake).unwrap();
    // Not a real switch handler: start-up goes on and resolves the data folder
    // at once. The switch name alone puts it under the guard, so it must panic.
    let mut child = Command::new(env!("CARGO_BIN_EXE_sugento"))
        .env("APPDATA", &fake)
        .env("XDG_CONFIG_HOME", &fake)
        .env("HOME", &fake)
        .env("USERPROFILE", &fake)
        .env_remove("SUGENTO_HOME")
        .arg("--mail-once")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if start.elapsed() > std::time::Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert!(
        status.is_some_and(|status| !status.success()),
        "the switch did not panic without its own folder"
    );
    assert_eq!(
        std::fs::read_dir(&fake).unwrap().count(),
        0,
        "the switch wrote to the data folder"
    );
    let _ = std::fs::remove_dir_all(&fake);
}
