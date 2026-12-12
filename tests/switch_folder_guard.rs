//! A test-only start switch must never reach a data folder it was not given.
//! `--guard-probe` is a switch that forgets to pass its own folder: it must
//! panic. The test hands the child its own temp folder through SUGENTO_HOME and
//! never relies on the child's default folder: it refuses to run the child
//! unless that folder is under the temp folder.

use std::process::Command;

#[test]
#[cfg(debug_assertions)]
fn a_test_only_switch_without_its_own_folder_panics() {
    let temp = std::env::temp_dir();
    let own = temp.join(format!("sugento-switch-guard-{}", std::process::id()));
    assert!(
        own.starts_with(&temp) && own != temp && !own.to_string_lossy().contains(".."),
        "refusing to run: {} is not a folder under the temp folder",
        own.display()
    );
    let _ = std::fs::remove_dir_all(&own);
    std::fs::create_dir_all(&own).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_sugento"))
        .env("SUGENTO_HOME", &own)
        .arg("--guard-probe")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success(), "the probe did not panic: {text}");
    assert!(
        text.contains("without passing its own"),
        "wrong failure: {text}"
    );
    assert_eq!(
        std::fs::read_dir(&own).unwrap().count(),
        0,
        "the switch wrote to its folder"
    );
    let _ = std::fs::remove_dir_all(&own);
}
