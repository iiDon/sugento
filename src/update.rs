//! Finds out if a newer Sugento was released, and installs it on one click.
//!
//! The check asks GitHub for the latest release of the project. It sends
//! nothing about the user. Installing downloads the release's own zip,
//! swaps the program file and starts the new one.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

/// This program's version.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/iiDon/sugento/releases/latest";
/// Where a person can get a release by hand.
pub const PAGE: &str = "https://github.com/iiDon/sugento/releases/latest";
/// The file of a release that holds the Windows program.
const ASSET: &str = "sugento-windows-x64.zip";

/// A release that is newer than this program.
#[derive(Debug, Clone)]
pub struct Release {
    pub version: String,
    /// The zip to download; empty when the release has none for this system.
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

/// Asks GitHub for the latest release. `None` when there is nothing newer,
/// or when GitHub could not be reached.
pub fn check() -> Option<Release> {
    let output = quiet("curl")
        .args([
            "-sL",
            "--max-time",
            "20",
            "-H",
            "User-Agent: sugento",
            LATEST,
        ])
        .output()
        .ok()?;
    let answer: Value = serde_json::from_slice(&output.stdout).ok()?;
    let version = answer["tag_name"].as_str()?.trim_start_matches('v');
    // `SUGENTO_UPDATE_TEST` makes any release count as newer, to try the
    // update without waiting for a real one.
    let forced = std::env::var_os("SUGENTO_UPDATE_TEST").is_some();
    if !forced && !newer(version, CURRENT) {
        return None;
    }
    let zip = answer["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|asset| asset["name"] == ASSET)
        .and_then(|asset| asset["browser_download_url"].as_str())
        .filter(|_| cfg!(windows))
        .unwrap_or_default();
    Some(Release {
        version: version.to_owned(),
        zip: zip.to_owned(),
    })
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
    let zip = folder.join(ASSET);
    let done = quiet("curl")
        .args(["-sfL", "--max-time", "300", "-o"])
        .arg(&zip)
        .arg(&release.zip)
        .status()
        .map_err(fail("Could not start the download"))?;
    if !done.success() {
        return Err("The download failed. Check the connection and try again.".to_owned());
    }
    // Windows comes with a `tar` that opens zip files.
    let done = quiet("tar")
        .arg("-xf")
        .arg(&zip)
        .arg("-C")
        .arg(&folder)
        .status()
        .map_err(fail("Could not unpack the download"))?;
    let fresh = folder.join("sugento.exe");
    if !done.success() || !fresh.exists() {
        return Err("The download could not be unpacked.".to_owned());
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
