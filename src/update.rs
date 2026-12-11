//! Finds out if a newer Sugento was released, and installs it on one click.
//!
//! The check asks GitHub for the latest release of the project. It sends
//! nothing about the user. Installing downloads the program file of the release,
//! checks it against the release's checksum list, swaps the program file and
//! starts the new one.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

/// This program's version.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// This address forwards to the page of the newest release, whose address
/// ends in its version. Unlike GitHub's API it has no hourly limit.
const LATEST: &str = "https://github.com/iiDon/sugento/releases/latest";
const DOWNLOAD: &str = "https://github.com/iiDon/sugento/releases/download";
/// The file of a release that lists the SHA-256 of every other file.
const SUMS: &str = "SHA256SUMS.txt";
/// Where a person can get a release by hand.
pub const PAGE: &str = "https://sugento.dev/#download";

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

/// The numbers of a version such as `v0.10.8`. A suffix such as `-rc1` or
/// `+build5` is cut off, and each part reads only its leading digits, so
/// `0.10.13-rc1` gives `[0, 10, 13]`.
fn numbers(version: &str) -> Vec<u64> {
    let plain = version
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or("");
    plain
        .split('.')
        .map(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().unwrap_or(0)
        })
        .collect()
}

/// True when `candidate` is a later version than `current`. A missing part
/// counts as 0, so `1.0` and `1.0.0` are the same version.
pub fn newer(candidate: &str, current: &str) -> bool {
    let mut candidate = numbers(candidate);
    let mut current = numbers(current);
    let len = candidate.len().max(current.len());
    candidate.resize(len, 0);
    current.resize(len, 0);
    candidate > current
}

/// The file of a release that is the program itself for this system, if it has
/// one. `system` and `chip` are named as in `std::env::consts`; `appimage`
/// says the program runs from an AppImage file that it may replace.
fn asset(system: &str, chip: &str, appimage: bool) -> Option<&'static str> {
    match (system, chip) {
        ("windows", _) => Some("sugento-windows-x64.exe"),
        ("macos", "aarch64") => Some("sugento-macos-arm64"),
        ("macos", "x86_64") => Some("sugento-macos-x64"),
        // Without an AppImage, the package manager owns the program.
        ("linux", "x86_64") if appimage => Some("Sugento-linux-x86_64.AppImage"),
        _ => None,
    }
}

/// The AppImage file this program runs from, if it runs from one.
fn appimage() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let file = PathBuf::from(std::env::var_os("APPIMAGE")?);
    // An AppImage passes these variables on to the programs it starts, so also
    // check that this program is inside it, not just started by one.
    let inside = PathBuf::from(std::env::var_os("APPDIR")?);
    let program = std::env::current_exe().ok()?;
    program.starts_with(inside).then_some(file)
}

/// True when this user is allowed to write to the file.
fn writable(file: &Path) -> bool {
    match std::fs::OpenOptions::new().append(true).open(file) {
        Ok(_) => true,
        // Linux does not open a running program for writing, but it says so
        // only when writing is allowed. Renaming such a file works.
        Err(error) => error.kind() == std::io::ErrorKind::ExecutableFileBusy,
    }
}

/// The file an update replaces: the AppImage, or else the program itself.
fn program_file() -> std::io::Result<PathBuf> {
    appimage().map_or_else(std::env::current_exe, Ok)
}

/// The `.app` folder of a program at `Sugento.app/Contents/MacOS/sugento`.
fn bundle(program: &Path) -> Option<&Path> {
    let app = program.ancestors().nth(3)?;
    (app.extension()? == "app").then_some(app)
}

/// Lets the new file be started. Windows has nothing to set.
fn make_executable(file: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

/// The version in GitHub's reply: the end of the address it forwards to.
fn version_in(headers: &str) -> Option<&str> {
    headers
        .lines()
        .filter(|line| line.to_ascii_lowercase().starts_with("location:"))
        .find_map(|line| line.trim().rsplit_once("/tag/v"))
        .map(|(_, version)| version.trim())
        .filter(|version| !version.is_empty())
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
    let version = version_in(&headers)
        .map(str::to_owned)
        .ok_or_else(|| UNREACHABLE.to_owned())?;
    // `SUGENTO_UPDATE_TEST` makes any release count as newer, to try the
    // update without waiting for a real one.
    let forced = std::env::var_os("SUGENTO_UPDATE_TEST").is_some();
    if !forced && !newer(&version, CURRENT) {
        return Ok(None);
    }
    let replaceable = appimage().is_some_and(|file| writable(&file));
    let zip = asset(std::env::consts::OS, std::env::consts::ARCH, replaceable)
        .map(|file| format!("{DOWNLOAD}/v{version}/{file}"))
        .unwrap_or_default();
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
    if let Ok(program) = program_file() {
        let _ = std::fs::remove_file(old_file(&program));
    }
}

/// The hash listed for `name` in a checksum list written by `sha256sum`.
fn listed_hash<'a>(sums: &'a str, name: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let (hash, file) = (parts.next()?, parts.next()?);
        // `*` before the name means the file was read as binary.
        (file.strip_prefix('*').unwrap_or(file) == name).then_some(hash)
    })
}

/// The SHA-256 of the bytes, in lower-case hex.
fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// True when the list has a hash for `name` and it is the hash of `bytes`.
fn matches_list(sums: &str, name: &str, bytes: &[u8]) -> bool {
    listed_hash(sums, name).is_some_and(|hash| hash.eq_ignore_ascii_case(&sha256(bytes)))
}

/// Checks the downloaded `file` against the checksum list of the release it
/// came from. `address` is where the file was downloaded from.
fn verify(file: &Path, address: &str) -> Result<(), String> {
    const NO_LIST: &str = "Could not get the checksum list of this release. Nothing was installed.";
    const MISMATCH: &str = "The download did not match its checksum. Nothing was installed.";
    let (release, name) = address.rsplit_once('/').ok_or(NO_LIST)?;
    let output = quiet("curl")
        .args(["-sfL", "--max-time", "30"])
        .arg(format!("{release}/{SUMS}"))
        .output()
        .map_err(fail("Could not start the download"))?;
    if !output.status.success() {
        return Err(NO_LIST.to_owned());
    }
    let bytes = std::fs::read(file).map_err(fail("Could not read the download"))?;
    if !matches_list(&String::from_utf8_lossy(&output.stdout), name, &bytes) {
        return Err(MISMATCH.to_owned());
    }
    Ok(())
}

/// Downloads the release and puts it in place of this program. With
/// `restart`, it also starts the new program; when that returns `Ok`, this
/// one should close.
pub fn install(release: &Release, restart: bool) -> Result<(), String> {
    if release.zip.is_empty() {
        return Err("This release has no download for this system.".to_owned());
    }
    let program = program_file().map_err(fail("Could not find the program"))?;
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
    // Nothing that fails the check is kept or installed.
    if let Err(error) = verify(&fresh, &release.zip) {
        let _ = std::fs::remove_file(&fresh);
        return Err(error);
    }
    // A running program cannot be overwritten on Windows, but it can be
    // renamed. So the old file steps aside and the new one takes its name.
    let old = old_file(&program);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&program, &old).map_err(fail("Could not replace the program"))?;
    if let Err(error) = std::fs::copy(&fresh, &program).and_then(|_| make_executable(&program)) {
        // Put the old one back, so the app still starts next time.
        let _ = std::fs::rename(&old, &program);
        return Err(format!("Could not replace the program: {error}"));
    }
    if cfg!(target_os = "macos") {
        if let Some(app) = bundle(&program) {
            // The old file goes first: the new signature would list it, and
            // it is deleted anyway.
            let _ = std::fs::remove_file(&old);
            // Signs the changed app locally. A failure is not fatal: the
            // downloaded program already starts by itself.
            let _ = quiet("codesign")
                .args(["--force", "--deep", "-s", "-"])
                .arg(app)
                .status();
        }
    }
    if restart {
        Command::new(&program)
            .args(std::env::args().skip(1))
            // The new app waits for this one to exit instead of being
            // refused by its lock.
            .env(crate::lock::HANDOVER, std::process::id().to_string())
            .spawn()
            .map_err(fail("Could not start the new version"))?;
    }
    let _ = std::fs::remove_dir_all(&folder);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        asset, bundle, listed_hash, matches_list, newer, numbers, old_file, sha256, version_in,
    };
    use std::path::Path;

    /// The SHA-256 of `abc`, from the standard's own example.
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn hashes_bytes() {
        assert_eq!(sha256(b"abc"), ABC);
    }

    #[test]
    fn finds_the_hash_of_a_file() {
        let sums = "11aa  first\n22bb  second\n";
        assert_eq!(listed_hash(sums, "second"), Some("22bb"));
    }

    #[test]
    fn reads_the_list_in_its_other_forms() {
        for sums in [
            "11aa *app.exe\n",
            "  11aa     app.exe  \n",
            "11aa  app.exe\r\n22bb  other\r\n",
        ] {
            assert_eq!(listed_hash(sums, "app.exe"), Some("11aa"), "{sums:?}");
        }
    }

    #[test]
    fn finds_no_hash_for_a_missing_name() {
        assert_eq!(listed_hash("11aa  app.exe.zip\n", "app.exe"), None);
        assert_eq!(listed_hash("11aa  evil-app.exe\n", "app.exe"), None);
        assert_eq!(listed_hash("app.exe\n", "app.exe"), None);
        assert_eq!(listed_hash("", "app.exe"), None);
    }

    #[test]
    fn compares_the_download_with_the_list() {
        let list = |hash: &str| format!("{hash}  app\r\n");
        assert!(matches_list(&list(ABC), "app", b"abc"));
        assert!(matches_list(
            &list(&ABC.to_ascii_uppercase()),
            "app",
            b"abc"
        ));
        assert!(!matches_list(&list(ABC), "app", b"abd"));
        assert!(!matches_list(&list(ABC), "other", b"abc"));
        assert!(!matches_list("", "app", b"abc"));
        // Not 64 hex characters: cut short, too long, or other text.
        assert!(!matches_list(&list(&ABC[..63]), "app", b"abc"));
        assert!(!matches_list(&list(&format!("{ABC}0")), "app", b"abc"));
        assert!(!matches_list(&list("not-a-hash"), "app", b"abc"));
    }

    #[test]
    fn picks_the_download() {
        let windows = Some("sugento-windows-x64.exe");
        assert_eq!(asset("windows", "x86_64", false), windows);
        assert_eq!(
            asset("macos", "aarch64", false),
            Some("sugento-macos-arm64")
        );
        assert_eq!(asset("macos", "x86_64", false), Some("sugento-macos-x64"));
        assert_eq!(
            asset("linux", "x86_64", true),
            Some("Sugento-linux-x86_64.AppImage")
        );
        assert_eq!(asset("linux", "x86_64", false), None);
        assert_eq!(asset("linux", "aarch64", true), None);
    }

    #[test]
    fn picks_the_windows_file_on_any_chip() {
        let windows = Some("sugento-windows-x64.exe");
        assert_eq!(asset("windows", "aarch64", false), windows);
        assert_eq!(asset("windows", "x86_64", true), windows);
    }

    #[test]
    fn picks_nothing_for_an_unknown_system() {
        assert_eq!(asset("freebsd", "x86_64", true), None);
        assert_eq!(asset("macos", "powerpc", false), None);
    }

    #[test]
    fn reads_the_version_from_the_reply() {
        let reply = "location: https://github.com/iiDon/sugento/releases/tag/v0.10.8";
        assert_eq!(version_in(reply), Some("0.10.8"));
    }

    #[test]
    fn reads_the_header_name_in_any_letter_case() {
        for name in ["location", "Location", "LOCATION"] {
            let reply = format!("{name}: https://example.com/releases/tag/v1.2.3");
            assert_eq!(version_in(&reply), Some("1.2.3"));
        }
    }

    #[test]
    fn drops_the_line_ending_after_the_version() {
        let address = "location: https://example.com/releases/tag/v1.2.3";
        assert_eq!(version_in(&format!("{address}\r")), Some("1.2.3"));
        assert_eq!(version_in(&format!("{address}\r\n\r\n")), Some("1.2.3"));
    }

    #[test]
    fn finds_the_address_among_other_headers() {
        let reply = "HTTP/2 302\r\n\
            x-note: https://example.com/releases/tag/v9.9.9\r\n\
            location: https://example.com/login\r\n\
            location: https://example.com/releases/tag/v1.2.3\r\n\
            content-length: 0\r\n\r\n";
        assert_eq!(version_in(reply), Some("1.2.3"));
    }

    #[test]
    fn finds_no_version_without_the_address() {
        assert_eq!(version_in(""), None);
        assert_eq!(version_in("HTTP/2 200\r\ncontent-length: 0\r\n"), None);
        assert_eq!(
            version_in("location: https://example.com/releases\r\n"),
            None
        );
    }

    #[test]
    fn finds_no_version_when_it_is_empty() {
        assert_eq!(
            version_in("location: https://example.com/releases/tag/v\r\n"),
            None
        );
    }

    #[test]
    fn names_the_old_file() {
        let old = |file: &str| old_file(&Path::new("folder").join(file));
        let folder = Path::new("folder");
        assert_eq!(old("sugento.exe"), folder.join("sugento.old"));
        assert_eq!(old("sugento"), folder.join("sugento.old"));
        assert_eq!(
            old("Sugento-linux-x86_64.AppImage"),
            folder.join("Sugento-linux-x86_64.old")
        );
    }

    #[test]
    fn finds_the_app_folder() {
        let inside = Path::new("/Applications/Sugento.app/Contents/MacOS/sugento");
        assert_eq!(bundle(inside), Some(Path::new("/Applications/Sugento.app")));
        assert_eq!(bundle(Path::new("/usr/local/bin/sugento")), None);
    }

    #[test]
    fn compares_versions() {
        assert!(newer("0.10.8", "0.10.7"));
        assert!(newer("v0.11.0", "0.10.9"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(!newer("0.10.7", "0.10.7"));
        assert!(!newer("0.9.9", "0.10.0"));
    }

    #[test]
    fn ignores_the_v_before_a_version() {
        assert_eq!(numbers("v0.10.8"), [0, 10, 8]);
        assert!(!newer("v0.10.8", "0.10.8"));
        assert!(!newer("0.10.8", "v0.10.8"));
    }

    #[test]
    fn compares_versions_with_missing_parts() {
        assert!(newer("0.11", "0.10.9"));
        assert!(newer("1", "0.99.99"));
        assert!(!newer("0.10", "0.10.1"));
    }

    #[test]
    fn counts_a_part_that_is_not_a_number_as_zero() {
        assert_eq!(numbers("1.x.3"), [1, 0, 3]);
        assert_eq!(numbers(""), [0]);
        assert!(!newer("latest", "0.10.8"));
        assert!(newer("0.10.8", "latest"));
    }

    #[test]
    fn counts_a_longer_version_as_later_when_the_start_matches() {
        assert!(newer("0.10.8.1", "0.10.8"));
        assert!(!newer("0.10.8", "0.10.8.1"));
        assert!(!newer("0.10.8.1", "0.10.9"));
    }

    #[test]
    fn treats_a_missing_part_as_zero() {
        assert!(!newer("1.0.0", "1.0"));
        assert!(!newer("1.0", "1.0.0"));
        assert!(newer("1.0.1", "1.0"));
        assert!(!newer("1.0", "1.0.1"));
    }

    #[test]
    fn cuts_off_a_suffix_before_reading_the_numbers() {
        assert_eq!(numbers("0.10.13-rc1"), [0, 10, 13]);
        assert_eq!(numbers("1.2.3+build5"), [1, 2, 3]);
        assert!(newer("0.10.13-rc1", "0.10.12"));
        assert!(!newer("0.10.13-rc1", "0.10.13"));
        assert!(!newer("0.10.12", "0.10.13-rc1"));
        assert!(!newer("0.10.13", "0.10.13-rc1"));
    }

    #[test]
    fn reads_only_the_leading_digits_of_a_part() {
        assert_eq!(numbers("1.2a.3"), [1, 2, 3]);
        assert_eq!(numbers("1.x2.3"), [1, 0, 3]);
    }
}
