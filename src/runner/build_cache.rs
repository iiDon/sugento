//! Shares compiled libraries between worker folders with `sccache`, when the
//! user has it installed. Without it, agents build as before. The app never
//! installs it.
//!
//! One shared `CARGO_TARGET_DIR` per repo would be faster but is not safe:
//! two worktrees of a repo get the same file names there, so one can run the
//! other's code, and builds wait for each other.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The environment to add for an agent that works in `cwd`.
pub fn vars(cwd: &Path) -> Vec<(&'static str, OsString)> {
    let env = |name: &str| std::env::var_os(name);
    let Some(home) = env("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".cargo")))
    else {
        return Vec::new();
    };
    // Every folder where Cargo would look for a config file.
    let mut configs: Vec<PathBuf> = cwd.ancestors().map(|dir| dir.join(".cargo")).collect();
    configs.push(home.clone());
    choose(env, &configs, &home.join("bin"))
}

fn choose(
    env: impl Fn(&str) -> Option<OsString>,
    configs: &[PathBuf],
    cargo_bin: &Path,
) -> Vec<(&'static str, OsString)> {
    // The user's own choice of wrapper wins, also an empty one ("none").
    if env("RUSTC_WRAPPER").is_some()
        || env("CARGO_BUILD_RUSTC_WRAPPER").is_some()
        || configs.iter().any(|dir| sets_wrapper(dir))
    {
        return Vec::new();
    }
    let name = format!("sccache{}", std::env::consts::EXE_SUFFIX);
    let path = env("PATH").unwrap_or_default();
    let Some(found) = std::env::split_paths(&path)
        // A relative entry would mean a program inside the worker's folder.
        .filter(|dir| dir.is_absolute())
        .chain([cargo_bin.to_path_buf()])
        .map(|dir| dir.join(&name))
        .find(|file| file.is_file())
    else {
        return Vec::new();
    };
    let mut vars = vec![("RUSTC_WRAPPER", found.into_os_string())];
    // If the cache's server stops answering, compile without it.
    if env("SCCACHE_IGNORE_SERVER_IO_ERROR").is_none() {
        vars.push(("SCCACHE_IGNORE_SERVER_IO_ERROR", "1".into()));
    }
    vars
}

fn sets_wrapper(dir: &Path) -> bool {
    ["config.toml", "config"].iter().any(|file| {
        std::fs::read_to_string(dir.join(file)).is_ok_and(|text| {
            text.lines().any(|line| {
                let line = line.trim_start();
                line.starts_with("rustc-wrapper") || line.starts_with("build.rustc-wrapper")
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder under the system temp folder. It is deleted when the test ends.
    struct TempFolder(PathBuf);

    impl TempFolder {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("sugento-cache-test-{label}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str, text: &str) -> PathBuf {
            let file = self.0.join(name);
            std::fs::write(&file, text).unwrap();
            file
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sccache_in(folder: &TempFolder) -> PathBuf {
        folder.file(&format!("sccache{}", std::env::consts::EXE_SUFFIX), "")
    }

    fn env_of<'a>(set: &'a [(&str, &Path)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            set.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.as_os_str().to_owned())
        }
    }

    #[test]
    fn an_installed_sccache_becomes_the_wrapper() {
        let folder = TempFolder::new("on-path");
        let tool = sccache_in(&folder);
        let nowhere = folder.0.join("none");
        let vars = choose(env_of(&[("PATH", &folder.0)]), &[], &nowhere);
        assert_eq!(
            vars,
            [
                ("RUSTC_WRAPPER", tool.clone().into_os_string()),
                ("SCCACHE_IGNORE_SERVER_IO_ERROR", "1".into()),
            ]
        );
        // `cargo install` puts it in Cargo's folder, which may not be on PATH.
        let vars = choose(env_of(&[]), &[], &folder.0);
        assert_eq!(vars[0], ("RUSTC_WRAPPER", tool.into_os_string()));
    }

    #[test]
    fn without_sccache_nothing_is_set() {
        let folder = TempFolder::new("absent");
        assert!(choose(env_of(&[("PATH", &folder.0)]), &[], &folder.0).is_empty());
    }

    #[test]
    fn a_wrapper_the_user_chose_is_kept() {
        let folder = TempFolder::new("own-choice");
        sccache_in(&folder);
        for name in ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"] {
            let set = [("PATH", folder.0.as_path()), (name, Path::new(""))];
            assert!(choose(env_of(&set), &[], &folder.0).is_empty());
        }
        folder.file("config.toml", "[build]\nrustc-wrapper = \"other\"\n");
        let configs = [folder.0.clone()];
        assert!(choose(env_of(&[]), &configs, &folder.0).is_empty());
    }
}
