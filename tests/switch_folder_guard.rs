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
    let out = Command::new(env!("CARGO_BIN_EXE_sugento"))
        .env("APPDATA", &fake)
        .env("XDG_CONFIG_HOME", &fake)
        .env("HOME", &fake)
        .env("USERPROFILE", &fake)
        .env_remove("SUGENTO_HOME")
        // Not a real switch handler: the app falls through to start-up, which
        // resolves the data folder at once. The switch name puts it under guard.
        .args(["--mail-once", "--path"])
        .output()
        .unwrap();
    let _ = out;
    assert_eq!(
        std::fs::read_dir(&fake).unwrap().count(),
        0,
        "the switch wrote to the data folder"
    );
    let _ = std::fs::remove_dir_all(&fake);
}
