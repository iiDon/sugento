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
//! - uploadpack / receivepack on a local remote, `git://` and `ext::`: the
//!   `protocol.<name>.allow=never` limits, on network calls (`ls-remote`).
//!   An ssh remote runs uploadpack on the server, not here.
//! - credentials: `credential.helper` is reset, then the user's global and
//!   system helpers are added back. Helpers named for one URL in the repo's
//!   own config are blanked. `core.askPass` and `core.gitProxy` are blank
//!   unless the user's global config sets them.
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
    git_proxy: Option<String>,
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
        let one = |key: &str| {
            ["--global", "--system"].iter().find_map(|scope| {
                plain(&["config", scope, "--get", key], &here)
                    .map(|text| text.trim().to_owned())
                    .filter(|text| !text.is_empty())
            })
        };
        let mut helpers = Vec::new();
        for scope in ["--system", "--global"] {
            if let Some(text) = plain(&["config", scope, "--get-all", "credential.helper"], &here) {
                helpers.extend(text.lines().map(str::to_owned).filter(|l| !l.is_empty()));
            }
        }
        User {
            ssh: one("core.sshCommand"),
            helpers,
            ask_pass: one("core.askPass"),
            git_proxy: one("core.gitProxy"),
        }
    })
}

/// The empty folder that `core.hooksPath` points at. It is in the app's data
/// folder, only the owner can use it, and anything found in it is removed.
fn hooks_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let base = if cfg!(test) {
            // Tests never touch the real data folder.
            std::env::temp_dir().join(format!("sugento-test-{}", std::process::id()))
        } else {
            crate::store::folder().unwrap_or_else(|| std::env::temp_dir().join("Sugento"))
        };
        let base = if base.is_absolute() {
            base
        } else {
            std::env::current_dir().map_or(base.clone(), |cwd| cwd.join(&base))
        };
        let dir = base.join("no-hooks");
        make_empty_private(&dir);
        dir
    })
    .clone()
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
        set("core.gitProxy", user.git_proxy.as_deref().unwrap_or(""));
        set("credential.helper", "");
        for helper in &user.helpers {
            set("credential.helper", helper);
        }
        for key in &local.credential_keys {
            set(key, "");
        }
        set("protocol.ext.allow", "never");
        if network {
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

/// Reads the repo's own config, through the hardened setup itself (reading
/// config runs nothing).
fn read_local(folder: &Path, user: &User, hooks: &Path) -> Local {
    let setup = Setup::new(user, hooks, false, &Local::default());
    let mut all = String::new();
    for scope in ["--local", "--worktree"] {
        let mut command = Command::new("git");
        command
            .args(["config", scope, "--includes", "--name-only", "--get-regexp"])
            .arg(r"^(filter|credential)\.")
            .current_dir(folder);
        setup.apply(&mut command);
        if let Ok(out) = command.output()
            && out.status.success()
        {
            all.push_str(&String::from_utf8_lossy(&out.stdout));
            all.push('\n');
        }
    }
    parse_local(&all)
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
