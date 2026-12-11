//! Saves and loads the app's data as one JSON file in the user's config folder.

use std::path::PathBuf;

use crate::model::State;

/// Where the data lives. `SUGENTO_HOME` moves it, which keeps test runs
/// away from the real data.
pub fn folder() -> Option<PathBuf> {
    match std::env::var_os("SUGENTO_HOME") {
        Some(home) => Some(PathBuf::from(home)),
        None => Some(dirs::config_dir()?.join("Sugento")),
    }
}

fn file() -> Option<PathBuf> {
    Some(folder()?.join("state.json"))
}

pub fn load() -> State {
    file()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save(state: &State) {
    let Some(path) = file() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string(state) {
        // Write to a second file first, so a crash never leaves half a file.
        let temporary = path.with_extension("json.tmp");
        if std::fs::write(&temporary, text).is_ok() {
            let _ = std::fs::rename(&temporary, &path);
        }
    }
}
