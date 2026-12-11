//! Saves and loads the app's data as one JSON file in the user's config folder.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Once;

use crate::model::{self, State};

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
    file().map(|path| load_from(&path)).unwrap_or_default()
}

pub fn save(state: &State) {
    // One backup for each start of the app.
    static BACKUP: Once = Once::new();
    if let Some(path) = file() {
        save_to(&path, state, &BACKUP);
    }
}

/// Reads the data. A file that is there but cannot be read is copied aside
/// first, because the next save writes over it.
fn load_from(path: &Path) -> State {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        // No file yet: this is the first start.
        Err(error) if error.kind() == ErrorKind::NotFound => return State::default(),
        Err(_) => {
            keep_bad_copy(path);
            return State::default();
        }
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        keep_bad_copy(path);
        State::default()
    })
}

/// Copies the file to `state.json.bad-<unix seconds>`. An older copy is never
/// written over: a second one in the same second gets `-1`, `-2` and so on.
fn keep_bad_copy(path: &Path) {
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let name = format!("json.bad-{}", model::now());
    for number in 0..100 {
        let copy = match number {
            0 => path.with_extension(&name),
            _ => path.with_extension(format!("{name}-{number}")),
        };
        match std::fs::File::create_new(copy) {
            Ok(mut file) => {
                let _ = file.write_all(&bytes);
                return;
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => return,
        }
    }
}

fn save_to(path: &Path, state: &State, backup: &Once) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    backup.call_once(|| back_up(path));
    if let Ok(text) = serde_json::to_string(state) {
        // Write to a second file first, so a crash never leaves half a file.
        let temporary = path.with_extension("json.tmp");
        if std::fs::write(&temporary, text).is_ok() {
            let _ = std::fs::rename(&temporary, path);
        }
    }
}

/// Copies the file to `state.json.bak`. A file that is not JSON is skipped,
/// so it cannot replace a good backup.
fn back_up(path: &Path) {
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    if serde_json::from_slice::<serde_json::Value>(&bytes).is_ok() {
        let _ = std::fs::write(path.with_extension("json.bak"), bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Column, Role, Who};

    /// A new, empty folder for one test.
    fn temp_folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("sugento-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn bad_copies(folder: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains("state.json.bad-"))
            .collect()
    }

    #[test]
    fn a_missing_file_is_a_first_start() {
        let folder = temp_folder("missing");
        let state = load_from(&folder.join("state.json"));
        assert!(state.projects.is_empty());
        assert!(bad_copies(&folder).is_empty());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_broken_file_is_kept() {
        let folder = temp_folder("broken");
        let path = folder.join("state.json");
        std::fs::write(&path, "{ half a file").unwrap();

        let state = load_from(&path);
        assert!(state.projects.is_empty());
        save_to(&path, &state, &Once::new());
        // A second broken file must not write over the first copy.
        std::fs::write(&path, "another broken file").unwrap();
        load_from(&path);

        let mut kept: Vec<String> = bad_copies(&folder)
            .iter()
            .map(|copy| std::fs::read_to_string(copy).unwrap())
            .collect();
        kept.sort();
        assert_eq!(kept, ["another broken file", "{ half a file"]);
        // Broken data is not a backup.
        assert!(!folder.join("state.json.bak").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_backup_is_written_once_per_start() {
        let folder = temp_folder("backup");
        let path = folder.join("state.json");
        let old = r#"{"projects":[],"current":null,"scale":2.0}"#;
        std::fs::write(&path, old).unwrap();

        let once = Once::new();
        let mut state = load_from(&path);
        state.scale = 3.0;
        save_to(&path, &state, &once);
        state.scale = 4.0;
        save_to(&path, &state, &once);

        let backup = std::fs::read_to_string(folder.join("state.json.bak")).unwrap();
        assert_eq!(backup, old);
        assert_eq!(load_from(&path).scale, 4.0);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn data_saved_by_version_0_10_13_still_loads() {
        // Never add newer fields to this file: it stands for a real user's data.
        let state: State = serde_json::from_str(include_str!("testdata/state-0.10.13.json"))
            .expect("old data must load; give new fields a serde default");
        assert_eq!(state.current, Some(0));
        let project = &state.projects[0];
        assert_eq!(project.name, "shop");
        assert_eq!(project.repos[0].name, "web");
        assert_eq!(project.agents.len(), 3);
        assert_eq!(project.agents[0].role, Role::Chief);
        assert_eq!(project.agents[1].role, Role::Lead { repo: 0 });
        assert_eq!(project.agents[2].role, Role::Worker { repo: 0, card: 4 });
        assert_eq!(
            project.agents[2].transcript[0].who,
            Who::From("lead:web".to_owned())
        );
        assert_eq!(project.cards[0].title, "Add the login page");
        assert_eq!(project.cards[0].column, Column::InReview);
        assert_eq!(project.cards[0].pr.as_ref().map(|pr| pr.number), Some(7));
    }
}
