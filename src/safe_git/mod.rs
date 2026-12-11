//! The one place the app starts `git` and `gh`. A repo (or a folder an agent
//! worked in) can carry its own config and hooks that run programs. Issue
//! #246 proved by run that these fire during the app's own calls:
//! `core.fsmonitor`, hooks (post-checkout), `core.hooksPath`,
//! `core.sshCommand`, `remote.<name>.uploadpack` on a local remote,
//! `credential.helper` and filter drivers. This only covers the app's own
//! calls; agents run git their own way.
//!
//! How each is closed. All settings go in through the environment
//! (`GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_n`, `GIT_CONFIG_VALUE_n`), which beats
//! repo config and which child processes (git started by `gh`) inherit:
//! - fsmonitor: `core.fsmonitor=false`.
//! - hooks: `core.hooksPath` is an empty folder the app owns in its data
//!   folder. The user's own global hooks do not run for the app's own calls.
//! - ssh: the user's global or system `core.sshCommand` (else `ssh`); the
//!   repo's value is never used. `GIT_SSH_COMMAND` and `GIT_SSH` from the
//!   app's own environment are kept.
//! - uploadpack / receivepack on a local remote, `git://` and `ext::`: on
//!   network calls (`ls-remote`) `protocol.allow=never` and only https and ssh
//!   are allowed. A local-path remote is therefore not reached by those calls
//!   (the answer is "unknown" and the work is kept); `file` stays allowed only
//!   for calls that stay on this computer (worktree add, first commit). An
//!   ssh remote runs uploadpack on the server, not here.
//! - filter drivers in submodules: their own config is listed too.
//! - credentials: `credential.helper` is reset, then the user's global and
//!   system helpers (also the ones named for one URL, such as what
//!   `gh auth setup-git` writes, and any set through include files) are added
//!   back. Helpers named for one URL in the repo's own config are blanked.
//!   `core.askPass` is blank unless the user's global config sets it.
//! - `core.gitProxy`: blanking it does nothing, so it is left alone. A proxy
//!   command only runs for `git://`, which the protocol limit refuses.
//! - signatures: `log.showSignature` and `merge.verifySignatures` are off, so
//!   a repo's `gpg.program` is never started by `git log`.
//! - filter drivers: every `filter.<name>.clean/smudge/process` in the repo's
//!   own config is blanked. The user's global ones (git-lfs) are kept.
//! - pager and editor: off.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

/// What the user's own (global and system) git config says.
#[derive(Default, Clone)]
struct User {
    ssh: Option<String>,
    helpers: Vec<String>,
    ask_pass: Option<String>,
    /// `(credential.<url>.helper, value)` from the user's own config.
    url_helpers: Vec<(String, String)>,
}

/// A git started for reading config, with no repo around it.
fn plain(args: &[&str], folder: &Path) -> Option<String> {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(folder)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, NO_WINDOW);
    let out = command.output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn user() -> &'static User {
    static USER: OnceLock<User> = OnceLock::new();
    USER.get_or_init(|| {
        let here = std::env::temp_dir();
        // `--includes`: values from included files count too.
        let one = |key: &str| {
            ["--global", "--system"].iter().find_map(|scope| {
                plain(&["config", scope, "--includes", "--get", key], &here)
                    .map(|text| text.trim().to_owned())
                    .filter(|text| !text.is_empty())
            })
        };
        let mut helpers = Vec::new();
        let mut url_helpers = Vec::new();
        for scope in ["--system", "--global"] {
            let args = [
                "config",
                scope,
                "--includes",
                "--get-regexp",
                r"^credential\.",
            ];
            if let Some(text) = plain(&args, &here) {
                let (plain_ones, per_url) = parse_helpers(&text);
                helpers.extend(plain_ones);
                url_helpers.extend(per_url);
            }
        }
        User {
            ssh: one("core.sshCommand"),
            helpers,
            ask_pass: one("core.askPass"),
            url_helpers,
        }
    })
}

/// From `--get-regexp` output (`key value` per line) to the plain helpers and
/// the ones named for one URL.
fn parse_helpers(text: &str) -> (Vec<String>, Vec<(String, String)>) {
    let mut plain_ones = Vec::new();
    let mut per_url = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() || !key.ends_with(".helper") {
            continue;
        }
        if key.eq_ignore_ascii_case("credential.helper") {
            plain_ones.push(value.to_owned());
        } else if key.matches('.').count() > 1 {
            per_url.push((key.to_owned(), value.to_owned()));
        }
    }
    (plain_ones, per_url)
}

/// The empty folder that `core.hooksPath` points at. It is in the app's data
/// folder, only the owner can use it, and anything found in it is removed.
/// When that folder cannot be made or does not check out (owner, rights, not a
/// link), a new folder with an unused name in the temp folder is made, so a
/// folder somebody else prepared is never used.
fn hooks_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        // Tests never touch the real data folder.
        let base = if cfg!(test) {
            None
        } else {
            crate::store::folder()
        };
        if let Some(base) = base {
            let base = if base.is_absolute() {
                base
            } else {
                std::env::current_dir().map_or(base.clone(), |cwd| cwd.join(&base))
            };
            let dir = base.join("no-hooks");
            make_empty_private(&dir);
            if owned_and_private(&dir) {
                return dir;
            }
        }
        fresh_private()
    })
    .clone()
}

/// A new folder that did not exist before, made by this process.
fn fresh_private() -> PathBuf {
    let tmp = std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    for n in 0..100u32 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let dir = tmp.join(format!("sugento-hooks-{}-{nanos}-{n}", std::process::id()));
        // `create_dir` fails when the name is taken.
        if std::fs::create_dir(&dir).is_ok() {
            make_empty_private(&dir);
            return dir;
        }
    }
    // Nothing else can be trusted: a name that is not a folder at all.
    tmp.join("sugento-no-hooks-unavailable")
}

/// Is `dir` a real folder (not a link) that is ours and closed to others?
fn owned_and_private(dir: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // The owner of a file made just now is this user.
        let probe = dir.join(format!(".owner-{}", std::process::id()));
        let Ok(file) = std::fs::File::create(&probe) else {
            return false;
        };
        let mine = file.metadata().map(|m| m.uid()).ok();
        let _ = std::fs::remove_file(&probe);
        mine == Some(meta.uid()) && meta.permissions().mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        // Windows: made with only the owner's rights by `make_empty_private`.
        true
    }
}

fn make_empty_private(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let _ = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir);
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let fresh = !dir.exists();
        let _ = std::fs::create_dir_all(dir);
        if fresh {
            // Only the owner, nothing inherited.
            let mut icacls = Command::new("icacls");
            icacls.arg(dir).arg("/inheritance:r").arg("/grant:r");
            icacls.arg(format!(
                "{}:(OI)(CI)F",
                std::env::var("USERNAME").unwrap_or_default()
            ));
            #[cfg(windows)]
            std::os::windows::process::CommandExt::creation_flags(&mut icacls, NO_WINDOW);
            let _ = icacls.stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
        }
    }
}

/// The settings and environment for one call.
struct Setup {
    config: Vec<(String, String)>,
}

impl Setup {
    /// `network` is for calls that reach a remote: no local-path, `git://` or
    /// `ext::` remote, so `remote.<name>.uploadpack` cannot run.
    fn new(user: &User, hooks: &Path, network: bool, local: &Local) -> Setup {
        let mut config: Vec<(String, String)> = Vec::new();
        let mut set = |key: &str, value: &str| config.push((key.to_owned(), value.to_owned()));
        set("core.fsmonitor", "false");
        set("core.hooksPath", &hooks.to_string_lossy());
        set("core.sshCommand", user.ssh.as_deref().unwrap_or("ssh"));
        set("core.pager", "cat");
        set("core.editor", ":");
        set("core.askPass", user.ask_pass.as_deref().unwrap_or(""));
        set("log.showSignature", "false");
        set("merge.verifySignatures", "false");
        set("credential.helper", "");
        for helper in &user.helpers {
            set("credential.helper", helper);
        }
        for key in &local.credential_keys {
            set(key, "");
        }
        for (key, value) in &user.url_helpers {
            set(key, value);
        }
        set("protocol.ext.allow", "never");
        if network {
            set("protocol.allow", "never");
            set("protocol.https.allow", "always");
            set("protocol.ssh.allow", "always");
            set("protocol.file.allow", "never");
            set("protocol.git.allow", "never");
        } else {
            set("protocol.file.allow", "user");
        }
        set("maintenance.auto", "false");
        set("gc.auto", "0");
        for name in &local.filters {
            set(&format!("filter.{name}.clean"), "");
            set(&format!("filter.{name}.smudge"), "");
            set(&format!("filter.{name}.process"), "");
            set(&format!("filter.{name}.required"), "false");
        }
        // The user's own `GIT_CONFIG_COUNT` settings stay, after ours.
        let count: usize = std::env::var("GIT_CONFIG_COUNT")
            .ok()
            .and_then(|text| text.parse().ok())
            .unwrap_or(0);
        for n in 0..count {
            if let (Ok(key), Ok(value)) = (
                std::env::var(format!("GIT_CONFIG_KEY_{n}")),
                std::env::var(format!("GIT_CONFIG_VALUE_{n}")),
            ) {
                config.push((key, value));
            }
        }
        Setup { config }
    }

    /// The `GIT_CONFIG_*` variables and a few more.
    fn vars(&self) -> Vec<(String, String)> {
        let mut vars = vec![("GIT_CONFIG_COUNT".to_owned(), self.config.len().to_string())];
        for (n, (key, value)) in self.config.iter().enumerate() {
            vars.push((format!("GIT_CONFIG_KEY_{n}"), key.clone()));
            vars.push((format!("GIT_CONFIG_VALUE_{n}"), value.clone()));
        }
        vars.push(("GIT_PAGER".to_owned(), "cat".to_owned()));
        vars.push(("GIT_EDITOR".to_owned(), ":".to_owned()));
        vars.push(("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()));
        vars
    }

    fn apply(&self, command: &mut Command) {
        for (key, value) in self.vars() {
            command.env(key, value);
        }
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_EXTERNAL_DIFF",
        ] {
            command.env_remove(key);
        }
        command.stdin(Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(command, NO_WINDOW);
    }
}

/// What the repo's own (local) config names that has to be blanked.
#[derive(Default)]
struct Local {
    filters: Vec<String>,
    /// Keys such as `credential.https://host.helper`.
    credential_keys: Vec<String>,
}

/// From key names, one per line, to what has to be blanked.
fn parse_local(keys: &str) -> Local {
    let mut local = Local::default();
    for key in keys.lines().map(str::trim) {
        if let Some((name, _)) = key.strip_prefix("filter.").and_then(|r| r.rsplit_once('.')) {
            if !local.filters.iter().any(|f| f == name) {
                local.filters.push(name.to_owned());
            }
        } else if key.starts_with("credential.")
            && key.ends_with(".helper")
            && key.matches('.').count() > 1
            && !local.credential_keys.iter().any(|k| k == key)
        {
            local.credential_keys.push(key.to_owned());
        }
    }
    local
}

/// Reads the repo's own config, and the config of its submodules, through the
/// hardened setup itself (reading config runs nothing).
fn read_local(folder: &Path, user: &User, hooks: &Path) -> Local {
    let setup = Setup::new(user, hooks, false, &Local::default());
    let mut all = String::new();
    let mut seen = 0;
    collect(folder, &setup, 0, &mut seen, &mut all);
    parse_local(&all)
}

fn collect(folder: &Path, setup: &Setup, depth: u32, seen: &mut u32, all: &mut String) {
    let ask = |args: &[&str]| {
        let mut command = Command::new("git");
        command.args(args).current_dir(folder);
        setup.apply(&mut command);
        command
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    for scope in ["--local", "--worktree"] {
        let args = [
            "config",
            scope,
            "--includes",
            "--name-only",
            "--get-regexp",
            r"^(filter|credential)\.",
        ];
        if let Some(text) = ask(&args) {
            all.push_str(&text);
            all.push('\n');
        }
    }
    // A status that looks inside submodules reads their config too.
    if depth >= 3 {
        return;
    }
    let args = [
        "config",
        "--file",
        ".gitmodules",
        "--get-regexp",
        r"^submodule\..*\.path$",
    ];
    for path in ask(&args).iter().flat_map(|text| text.lines()) {
        let Some((_, path)) = path.split_once(char::is_whitespace) else {
            continue;
        };
        let path = Path::new(path.trim());
        let safe = path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        let inner = folder.join(path);
        if safe && *seen < 50 && inner.join(".git").exists() {
            *seen += 1;
            collect(&inner, setup, depth + 1, seen, all);
        }
    }
}

fn make(folder: &Path, network: bool) -> Command {
    let user = user();
    let hooks = hooks_dir();
    let local = read_local(folder, user, &hooks);
    build(folder, &Setup::new(user, &hooks, network, &local))
}

fn build(folder: &Path, setup: &Setup) -> Command {
    let mut command = Command::new("git");
    command.arg("--no-pager").current_dir(folder);
    setup.apply(&mut command);
    command
}

/// A git command for a call that stays on this computer.
pub fn command(folder: &Path) -> Command {
    make(folder, false)
}

/// A git command for a call that reaches a remote (`ls-remote`, `fetch`,
/// `push`). A failure there is treated by the callers as "unknown".
pub fn network(folder: &Path) -> Command {
    make(folder, true)
}

/// A `gh` command with the same environment, because `gh` runs git itself.
pub fn gh(folder: &Path) -> Command {
    let user = user();
    let hooks = hooks_dir();
    let local = read_local(folder, user, &hooks);
    let mut command = Command::new("gh");
    command.current_dir(folder);
    Setup::new(user, &hooks, true, &local).apply(&mut command);
    command
}

#[cfg(test)]
mod tests;
