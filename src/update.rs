//! Finds out if a newer Sugento was released, and installs it on one click.
//!
//! The check asks GitHub for the latest release of the project. It sends
//! nothing about the user. Installing downloads the program file of the release,
//! swaps the program file and starts the new one.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// This program's version.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// This address forwards to the page of the newest release, whose address
/// ends in its version. Unlike GitHub's API it has no hourly limit.
const LATEST: &str = "https://github.com/iiDon/sugento/releases/latest";
const DOWNLOAD: &str = "https://github.com/iiDon/sugento/releases/download";
/// Where a person can get a release by hand.
pub const PAGE: &str = "https://sugento.dev/#download";
/// The file of a release that is the Windows program itself.
const ASSET: &str = "sugento-windows-x64.exe";

/// A release that is newer than this program.
#[derive(Debug, Clone)]
pub struct Release {
    pub version: String,
    /// The file to download; empty when the release has none for this system.
    pub zip: String,
}

fn quiet(program: &str) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

/// The numbers of a version such as `v0.10.8`.
fn numbers(version: &str) -> Vec<u64> {
    version
        .trim_start_matches('v')
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

/// True when `candidate` is a later version than `current`.
pub fn newer(candidate: &str, current: &str) -> bool {
    numbers(candidate) > numbers(current)
}

/// Asks GitHub for the latest release. `Ok(None)` when there is nothing
/// newer; an error when GitHub could not be reached.
pub fn check() -> Result<Option<Release>, String> {
    const UNREACHABLE: &str = "Could not reach GitHub. Check the connection and try again.";
    let output = quiet("curl")
        .args([
            "-sI",
            "--max-time",
            "20",
            "-H",
            "User-Agent: sugento",
            LATEST,
        ])
        .output()
        .map_err(|_| UNREACHABLE.to_owned())?;
    let headers = String::from_utf8_lossy(&output.stdout);
    let version = headers
        .lines()
        .filter(|line| line.to_ascii_lowercase().starts_with("location:"))
        .find_map(|line| line.trim().rsplit_once("/tag/v"))
        .map(|(_, version)| version.trim().to_owned())
        .filter(|version| !version.is_empty())
        .ok_or_else(|| UNREACHABLE.to_owned())?;
    // `SUGENTO_UPDATE_TEST` makes any release count as newer, to try the
    // update without waiting for a real one.
    let forced = std::env::var_os("SUGENTO_UPDATE_TEST").is_some();
    if !forced && !newer(&version, CURRENT) {
        return Ok(None);
    }
    let zip = if cfg!(windows) {
        format!("{DOWNLOAD}/v{version}/{ASSET}")
    } else {
        String::new()
    };
    Ok(Some(Release { version, zip }))
}

/// Turns a file or program error into a sentence.
fn fail(what: &'static str) -> impl Fn(std::io::Error) -> String {
    move |error| format!("{what}: {error}")
}

/// The old program file, kept beside the new one until the next start.
fn old_file(program: &Path) -> PathBuf {
    program.with_extension("old")
}

/// Removes what the last update left behind.
pub fn tidy() {
    if let Ok(program) = std::env::current_exe() {
        let _ = std::fs::remove_file(old_file(&program));
    }
}

/// Downloads the release and puts it in place of this program. With
/// `restart`, it also starts the new program; when that returns `Ok`, this
/// one should close.
pub fn install(release: &Release, restart: bool) -> Result<(), String> {
    if release.zip.is_empty() {
        return Err("This release has no download for this system.".to_owned());
    }
    let program = std::env::current_exe().map_err(fail("Could not find the program"))?;
    let folder = std::env::temp_dir().join("sugento-update");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).map_err(fail("Could not make a folder"))?;
    let fresh = folder.join("sugento.exe");
    let done = quiet("curl")
        .args(["-sfL", "--max-time", "300", "-o"])
        .arg(&fresh)
        .arg(&release.zip)
        .status()
        .map_err(fail("Could not start the download"))?;
    // A real program file is several megabytes; anything tiny is an error
    // page, not the app.
    let size = std::fs::metadata(&fresh)
        .map(|file| file.len())
        .unwrap_or(0);
    if !done.success() || size < 1_000_000 {
        return Err("The download failed. Check the connection and try again.".to_owned());
    }
    // A running program cannot be overwritten on Windows, but it can be
    // renamed. So the old file steps aside and the new one takes its name.
    let old = old_file(&program);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&program, &old).map_err(fail("Could not replace the program"))?;
    if let Err(error) = std::fs::copy(&fresh, &program) {
        // Put the old one back, so the app still starts next time.
        let _ = std::fs::rename(&old, &program);
        return Err(format!("Could not replace the program: {error}"));
    }
    if restart {
        Command::new(&program)
            .args(std::env::args().skip(1))
            .spawn()
            .map_err(fail("Could not start the new version"))?;
    }
    let _ = std::fs::remove_dir_all(&folder);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn compares_versions() {
        assert!(newer("0.10.8", "0.10.7"));
        assert!(newer("v0.11.0", "0.10.9"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(!newer("0.10.7", "0.10.7"));
        assert!(!newer("0.9.9", "0.10.0"));
    }
}
