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
//! - uploadpack / receivepack on a local remote, `git://` and `ext::`:
//!   `protocol.allow=never` on every call; network calls (`ls-remote`, fetch, push) allow
//!   only https and ssh. A local-path remote is therefore not reached (the
//!   answer is "unknown" and the work is kept). Local calls need no transport,
//!   and `GIT_NO_LAZY_FETCH=1` stops a partial-clone remote (a repo's own
//!   `uploadpack`) from being started by a missing object. An ssh remote runs
//!   uploadpack on the server, not here.
//! - includes: a condition such as `includeIf "gitdir:**/worktrees/**"` or
//!   `onbranch:` can be false where the config is read and true where git
//!   runs. So the config is read from the folder a call runs in (a worktree is
//!   made with `--no-checkout` first, read, then filled), and every
//!   `include.path` / `includeIf.*.path` file is also read directly, whatever
//!   its condition. An include that exists but cannot be read refuses the call.
//! - filter drivers in submodules: every gitlink in the index is listed (not
//!   only `.gitmodules`) and its own config read. Too many or too deep: the
//!   call is refused, so the caller says "unknown" and keeps the work.
//! - credentials: `credential.helper` is reset, then the user's global and
//!   system helpers (also the ones named for one URL, such as what
//!   `gh auth setup-git` writes, and any set through include files) are added
//!   back. Helpers named for one URL in the repo's own config are blanked.
//!   `core.askPass` is blank unless the user's global config sets it.
//! - `core.gitProxy`: blanking it does nothing, so it is left alone. A proxy
//!   command only runs for `git://`, which the protocol limit refuses.
//! - signatures: `log.showSignature` and `merge.verifySignatures` are off, so
//!   a repo's `gpg.program` is never started by `git log`. `commit.gpgSign`
//!   and `tag.gpgSign` are off for the same reason: the app's own first
//!   commit is not signed.
//! - filter drivers: every `filter.<name>.clean/smudge/process` in the repo's
//!   own config is blanked. The user's global ones are kept (git-lfs is
//!   handled below).
//! - git-lfs: the app's own git calls never start it. `filter.lfs.clean`,
//!   `smudge` and `process` are blank and `filter.lfs.required` is false, and
//!   `GIT_LFS_SKIP_SMUDGE=1` is set, in every repo. git-lfs reads config its
//!   own way (line by line, so a newline or `=` in a value or name hides keys
//!   from git), has programs a repo can name (`lfs.extension.*`, custom
//!   transfer agents, per-URL agents) and can contact a repo-chosen host
//!   (`.lfsconfig`); not starting it closes all of that at once. Trade-offs:
//!   a worktree the app makes holds pointer files until the agent runs
//!   `git lfs pull` (the worker brief says so). An unchanged pulled file shows
//!   clean; once git's cached file times are stale (a checkout, a touch, an
//!   edit) it shows modified in the app's own `git status`. keep then only
//!   forgives a file when HEAD holds a strict pointer and the file's size and
//!   sha256 equal the pointer's (`keep::only_pulled_lfs`); any other
//!   difference keeps the worktree.
//! - http: every `http.*` / `https.*` key the repo's config sets (proxy,
//!   `curloptResolve`, `sslCAInfo`, `sslBackend`, `sslVerify`, also named for one
//!   URL) is put back to the user's own value, else git's default, and
//!   `remote.*.proxy`, `core.gitProxy` and `ssh.variant` likewise, so a repo
//!   cannot send the credential to a server it picked. `url.*.insteadOf` cannot
//!   be undone (values add up): a call that reaches a remote is refused when
//!   the repo has one. Diff and merge drivers (`diff.external`, `diff.*.command`,
//!   `diff.*.textconv`, `merge.*.driver`) from the repo's config are blanked too.
//! - pager and editor: off.
//! - fail closed: a config read, `rev-parse` or `ls-files` that fails in a
//!   repo refuses the call (a folder that is no repo, such as a `git init`
//!   target, has nothing to read).
//! - keep always keeps a worktree whose remote is a local path: network calls
//!   to local paths are refused, so the answer is "unknown". `.envrc` and
//!   Claude plugins the user enabled (#246) are not covered here.
//! - the LFS filter is off for the app's own calls, so a `git add` made by the
//!   app would store LFS-tracked files as raw bytes. Today the app stages only
//!   its own new `README.md` (`add_repo`); a test fails on any other app-side
//!   `add`.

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
    /// Every `http.*` and `https.*` entry (key as git prints it, value) from
    /// the user's own config.
    http: Vec<(String, String)>,
}

impl User {
    /// The user's values for a key a repo also sets: its own entries; for a
    /// key named for one URL, else the plain `http.<name>` ones (a company
    /// proxy still applies there). Empty when the user has none.
    fn http_values(&self, key: &str) -> Vec<&str> {
        let find = |wanted: &str| -> Vec<&str> {
            self.http
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(wanted))
                .map(|(_, v)| v.as_str())
                .collect()
        };
        let exact = find(key);
        if !exact.is_empty() {
            return exact;
        }
        match key.split_once('.') {
            Some((family, rest)) if rest.contains('.') => {
                let name = rest.rsplit('.').next().unwrap_or("");
                find(&format!("{family}.{name}"))
            }
            _ => exact,
        }
    }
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

/// Builds a command on a blocking thread. `command`, `gh` and the like run
/// `git config` and read files, and `user()` runs git once: none of that may
/// happen while iced polls an async task on the window thread (#378).
pub async fn built<T: Send + 'static>(make: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(make).await {
        Ok(done) => done,
        Err(error) => match error.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            Err(error) => panic!("a command could not be built: {error}"),
        },
    }
}

fn user() -> &'static User {
    static USER: OnceLock<User> = OnceLock::new();
    USER.get_or_init(read_user)
}

static UI_THREAD: OnceLock<std::thread::ThreadId> = OnceLock::new();

/// Marks the calling thread as the one that draws the window. Every builder
/// here runs git (config reads) while it builds, so none may be called on it.
pub fn mark_ui_thread() {
    let _ = UI_THREAD.set(std::thread::current().id());
}

/// Debug builds: a builder called on the UI thread panics in tests and is
/// logged once in the app. Release builds do nothing.
fn not_on_ui_thread() {
    check_not_on(UI_THREAD.get());
}

/// The check itself, with the marked thread given, so a test can use its own.
fn check_not_on(marked: Option<&std::thread::ThreadId>) {
    if cfg!(debug_assertions) && marked == Some(&std::thread::current().id()) {
        assert!(
            !cfg!(test),
            "a safe_git builder was called on the UI thread"
        );
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            eprintln!(
                "safe_git: a command was built on the UI thread (it runs git):\n{}",
                std::backtrace::Backtrace::force_capture()
            );
        });
    }
}

/// Starts reading the user's git settings on a background thread, so the
/// first `command()` finds them ready. Call it first thing at app start.
pub fn prefetch() {
    prefetch_with(|| {
        user();
        env_config_works();
    });
}

/// `prefetch` with its work passed in (a slow fake one in tests).
fn prefetch_with(work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("git-user-prefetch".into())
        .spawn(work);
}

/// The user's git settings, read with `git config` (about 8 reads).
fn read_user() -> User {
    read_user_with(&plain)
}

/// `read_user` with the git runner passed in (a fake one in tests).
fn read_user_with(plain: &dyn Fn(&[&str], &Path) -> Option<String>) -> User {
    {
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
        let mut http = Vec::new();
        for scope in ["--system", "--global"] {
            let args = ["config", scope, "--includes", "--get-regexp", r"^https?\."];
            if let Some(text) = plain(&args, &here) {
                http.extend(parse_http(&text));
            }
        }
        User {
            http,
            ssh: one("core.sshCommand"),
            helpers,
            ask_pass: one("core.askPass"),
            url_helpers,
        }
    }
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

/// From `--get-regexp ^https?\.` output (`key value` per line) to entries.
fn parse_http(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| line.split_once(char::is_whitespace))
        .map(|(key, value)| (key.to_owned(), value.trim().to_owned()))
        .collect()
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
            if use_if_ours(&dir) {
                return dir;
            }
        }
        fresh_private()
    })
    .clone()
}

/// Makes `dir` empty and private, but only when it is a real folder that is
/// ours: a link or somebody else's folder is refused before anything in it is
/// removed or changed.
fn use_if_ours(dir: &Path) -> bool {
    use_if_ours_checked(dir, owned_by_me)
}

fn use_if_ours_checked(dir: &Path, mine: impl Fn(&Path) -> bool) -> bool {
    let is_link =
        std::fs::symlink_metadata(dir).is_ok_and(|meta| !meta.is_dir() || is_reparse(&meta));
    if is_link || !mine(dir) {
        return false;
    }
    make_empty_private(dir);
    owned_and_private(dir)
}

/// Does `dir` not exist yet, or belong to this user? Read from the folder's
/// own metadata: no file is made anywhere.
pub(crate) fn owned_by_me(dir: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return true;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `geteuid` has no arguments and cannot fail.
        meta.uid() == unsafe { libc::geteuid() }
    }
    #[cfg(windows)]
    {
        // A junction or link is refused; the owner must be the current user.
        !is_reparse(&meta) && windows_owner::is_current_user(dir)
    }
}

/// Is this a link, junction or other reparse point (Windows only)?
fn is_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// The owner SID of a path against the SID of this process's user.
#[cfg(windows)]
mod windows_owner {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID, TOKEN_OWNER, TOKEN_QUERY,
        TOKEN_USER, TokenOwner, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// Is the owner of `path` this user's SID, or the default owner of this
    /// process's token? (An elevated run owns what it makes as the
    /// Administrators group, not as the user.) `false` on any error: an
    /// unknown owner is not trusted.
    pub fn is_current_user(path: &Path) -> bool {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: plain calls with valid pointers; the descriptor is freed and
        // the token buffers are owned below.
        unsafe {
            let mut owner: PSID = std::ptr::null_mut();
            let mut descriptor = std::ptr::null_mut();
            let code = GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            );
            if code != 0 || owner.is_null() {
                return false;
            }
            let mut token: HANDLE = std::ptr::null_mut();
            let same = if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0 {
                let user = token_sid(token, TokenUser, |buf| (*buf.cast::<TOKEN_USER>()).User.Sid);
                let default_owner =
                    token_sid(token, TokenOwner, |buf| (*buf.cast::<TOKEN_OWNER>()).Owner);
                CloseHandle(token);
                [user, default_owner]
                    .into_iter()
                    .flatten()
                    .any(|sid| EqualSid(sid.0, owner) != 0)
            } else {
                false
            };
            LocalFree(descriptor);
            same
        }
    }

    /// A SID read from a token, with the buffer that holds it.
    struct Sid(PSID, #[allow(dead_code)] Vec<u64>);

    /// # Safety
    /// `token` is an open token; `pick` reads the right struct for `class`.
    unsafe fn token_sid(
        token: HANDLE,
        class: i32,
        pick: impl Fn(*const u8) -> PSID,
    ) -> Option<Sid> {
        unsafe {
            let mut need = 0u32;
            GetTokenInformation(token, class, std::ptr::null_mut(), 0, &mut need);
            // 8-byte aligned, as the token structs need.
            let mut buf = vec![0u64; (need as usize).div_ceil(8).max(1)];
            let got = GetTokenInformation(token, class, buf.as_mut_ptr().cast(), need, &mut need);
            (got != 0).then(|| Sid(pick(buf.as_ptr().cast()), buf))
        }
    }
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
    unavailable_hooks()
}

/// A hooks path that is no folder and cannot be made one by somebody else: the
/// null device, so git finds no hook in it. (A fixed name in a shared temp
/// folder could be prepared by another user.)
fn unavailable_hooks() -> PathBuf {
    PathBuf::from(if cfg!(windows) { "NUL" } else { "/dev/null" })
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
        // SAFETY: `geteuid` has no arguments and cannot fail.
        meta.uid() == unsafe { libc::geteuid() } && meta.permissions().mode() & 0o077 == 0
    }
    #[cfg(windows)]
    {
        // Made with only the owner's rights by `make_empty_private`.
        !is_reparse(&meta) && windows_owner::is_current_user(dir)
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
        set("commit.gpgSign", "false");
        set("tag.gpgSign", "false");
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
        // No call of the app needs a transport except the network ones, and
        // a repo can make a local call fetch (a partial-clone remote with its
        // own `uploadpack`), so every transport is off unless a network call
        // needs it.
        set("protocol.allow", "never");
        set("protocol.ext.allow", "never");
        set("protocol.file.allow", "never");
        set("protocol.git.allow", "never");
        if network {
            set("protocol.https.allow", "always");
            set("protocol.ssh.allow", "always");
        }
        // Bundle downloads do not go through `protocol.allow`: a repo's
        // `fetch.bundleURI` would reach any host on a fetch.
        set("fetch.bundleURI", "");
        set("transfer.bundleURI", "false");
        set("maintenance.auto", "false");
        set("gc.auto", "0");
        // git-lfs is never started by the app's own calls (see the top).
        for key in ["clean", "smudge", "process"] {
            set(&format!("filter.lfs.{key}"), "");
        }
        set("filter.lfs.required", "false");
        let mut names: Vec<&str> = Vec::new();
        for key in &local.filters {
            set(key, "");
            if let Some((name, _)) = key.strip_prefix("filter.").and_then(|r| r.rsplit_once('.'))
                && !names.contains(&name)
            {
                names.push(name);
                set(&format!("filter.{name}.required"), "false");
            }
        }
        // A repo must not steer where the traffic goes or how the server is
        // checked (a proxy, `curloptResolve`, its own CA file, `sslVerify`):
        // the user's credential would go to a server the repo chose. Every
        // `http.*` and `https.*` key the repo sets is put back to the user's
        // own value, or to git's default when the user has none.
        for (key, default) in [("http.proxy", ""), ("http.sslVerify", "true")] {
            set(key, default);
            for value in user.http_values(key) {
                set(key, value);
            }
        }
        for (key, default) in &local.other {
            set(key, default);
            for value in user.http_values(key) {
                set(key, value);
            }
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
        // A missing object in a partial clone must not start a fetch.
        vars.push(("GIT_NO_LAZY_FETCH".to_owned(), "1".to_owned()));
        vars.push(("GIT_LFS_SKIP_SMUDGE".to_owned(), "1".to_owned()));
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
            "GIT_ALLOW_PROTOCOL",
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
    /// Keys such as `filter.evil.clean`.
    filters: Vec<String>,
    /// Keys such as `credential.https://host.helper`.
    credential_keys: Vec<String>,
    /// Keys such as `diff.x.textconv`, `merge.x.driver`, `remote.x.proxy` or
    /// any `http.*`, each with the harmless value that replaces it.
    other: Vec<(String, String)>,
    /// The repo rewrites URLs (`url.*.insteadOf`). That cannot be undone by a
    /// setting (values add up), so a call that reaches a remote is refused.
    rewrites: bool,
}

/// From the repo's config entries (exact key, value) to what is blanked.
fn parse_local(entries: &[(String, String)]) -> Local {
    let mut local = Local::default();
    for (key, _) in entries {
        let key = key.as_str();
        if key.starts_with("filter.") && key.matches('.').count() >= 2 {
            if !local.filters.iter().any(|k| k == key) {
                local.filters.push(key.to_owned());
            }
        } else if key.starts_with("credential.")
            && key.ends_with(".helper")
            && key.matches('.').count() > 1
            && !local.credential_keys.iter().any(|k| k == key)
        {
            local.credential_keys.push(key.to_owned());
        } else if is_rewrite(key) {
            local.rewrites = true;
        } else if let Some(safe) = harmless_value(key)
            && !local.other.iter().any(|(k, _)| k == key)
        {
            local.other.push((key.to_owned(), safe.to_owned()));
        }
    }
    local
}

/// `url.<base>.insteadOf` and `.pushInsteadOf`.
fn is_rewrite(key: &str) -> bool {
    let low = key.to_ascii_lowercase();
    low.starts_with("url.") && (low.ends_with(".insteadof") || low.ends_with(".pushinsteadof"))
}

/// For a key that can start a program or steer traffic: the value that does
/// neither (git's default). Matched on the lower-cased key (the section and the
/// last part are case-blind, a middle part is a name or URL).
fn harmless_value(key: &str) -> Option<&'static str> {
    let low = key.to_ascii_lowercase();
    let dots = key.matches('.').count();
    let last = low.rsplit('.').next().unwrap_or("");
    match low.split('.').next().unwrap_or("") {
        "diff" if low == "diff.external" => Some(""),
        "diff" if dots >= 2 && (last == "command" || last == "textconv") => Some(""),
        "merge" if dots >= 2 && last == "driver" => Some(""),
        "remote" if dots >= 2 && last == "proxy" => Some(""),
        "core" if low == "core.gitproxy" => Some(""),
        "ssh" if low == "ssh.variant" => Some("auto"),
        "http" | "https" if dots >= 1 => http_default(last),
        _ => None,
    }
}

/// Git's default for one `http.*` variable. The number settings are left alone
/// (they steer nothing, and an empty value is an error for them); a name
/// that is not known is emptied.
fn http_default(name: &str) -> Option<&'static str> {
    match name {
        "maxrequests" | "minsessions" | "postbuffer" | "lowspeedlimit" | "lowspeedtime" => None,
        "sslverify" | "schannelcheckrevoke" => Some("true"),
        "emptyauth"
        | "noepsv"
        | "savecookies"
        | "sslcertpasswordprotected"
        | "proxysslkeypasswordprotected"
        | "schannelusesslcainfo"
        | "ssltry" => Some("false"),
        "followredirects" => Some("initial"),
        "delegation" | "proactiveauth" => Some("none"),
        _ => Some(""),
    }
}

const MAX_INCLUDES: usize = 30;
const MAX_INCLUDE_DEPTH: u32 = 5;

/// The files named by `include.path` and `includeIf.<condition>.path`. A
/// relative path is from the folder of the file that names it; `~/` is the
/// home folder.
fn include_targets(entries: &[(String, String)], dir: &Path) -> Vec<PathBuf> {
    entries
        .iter()
        .filter(|(key, _)| {
            key == "include.path" || (key.starts_with("includeif.") && key.ends_with(".path"))
        })
        .map(|(_, value)| match value.strip_prefix("~/") {
            Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
            None => dir.join(value),
        })
        .collect()
}

/// `git config -z --list` output to `(key, value)`: the key is cut at the
/// first newline, so a name with spaces stays whole.
fn parse_entries(out: &[u8]) -> Vec<(String, String)> {
    out.split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let text = String::from_utf8_lossy(entry);
            match text.split_once('\n') {
                Some((key, value)) => (key.to_owned(), value.to_owned()),
                None => (text.into_owned(), String::new()),
            }
        })
        .collect()
}

const MAX_DEPTH: u32 = 3;
const MAX_SUBMODULES: u32 = 50;

/// Reads the repo's own config, and the config of every gitlink it holds,
/// through the hardened setup itself (reading config runs nothing). `Err`
/// when there is too much to look at: the caller refuses the call.
fn read_local(folder: &Path, user: &User, hooks: &Path, env_ok: bool) -> Result<Local, String> {
    let setup = Setup::new(user, hooks, false, &Local::default());
    let mut all = Vec::new();
    let mut seen = 0;
    collect(folder, &setup, env_ok, 0, &mut seen, &mut all)?;
    Ok(parse_local(&all))
}

fn collect(
    folder: &Path,
    setup: &Setup,
    env_ok: bool,
    depth: u32,
    seen: &mut u32,
    all: &mut Vec<(String, String)>,
) -> Result<(), String> {
    // `Err` is the stderr text of a failed read.
    let ask = |args: &[&str]| -> Result<Vec<u8>, String> {
        let mut command = Command::new("git");
        // Old git ignores the environment form: the settings go in as `-c`
        // here too, so a repo's fsmonitor does not run during these reads.
        if !env_ok && !add_c(&mut command, setup) {
            return Err("keys with an equals sign on old git".to_owned());
        }
        command.args(args).current_dir(folder);
        setup.apply(&mut command);
        // The message is matched below: no translation.
        command.env("LC_ALL", "C").env("LANGUAGE", "C");
        let out = command.output().map_err(|error| error.to_string())?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    };
    // A folder that is no repo (a new `git init` or `clone` target) has
    // nothing to read. Any other failed read refuses the call: fail closed.
    let common = match ask(&["rev-parse", "--git-common-dir"]) {
        Ok(out) => folder.join(String::from_utf8_lossy(&out).trim()),
        Err(text) if text.contains("not a git repository") => return Ok(()),
        Err(text) => return Err(format!("git could not read the repo: {text}")),
    };
    let mut direct: Vec<(String, String)> = Vec::new();
    let read = |scope: &str| {
        let args = ["config", "-z", "--includes", scope, "--list"];
        ask(&args).map_err(|text| format!("config could not be read: {text}"))
    };
    direct.extend(parse_entries(&read("--local")?));
    // `config.worktree` (in this worktree's own git dir; the common dir for
    // the main one) is always read as a file, whatever `extensions.worktreeConfig`
    // says or however an include changes it: git honours that key only from
    // the repo's own config, so it is not asked. Only a missing file means nothing to read.
    let git_dir = match ask(&["rev-parse", "--git-dir"]) {
        Ok(out) => folder.join(String::from_utf8_lossy(&out).trim()),
        Err(text) => return Err(format!("git could not read the repo: {text}")),
    };
    let own = git_dir.join("config.worktree");
    let mut own_entries = Vec::new();
    // Only "not found" means there is no file; any other error (no rights, a
    // bad path) refuses the call.
    let present = match own.symlink_metadata() {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(format!("config.worktree cannot be checked: {error}")),
    };
    if present {
        let args = [
            "config",
            "--file",
            &own.to_string_lossy(),
            "--no-includes",
            "-z",
            "--list",
        ];
        let out = ask(&args).map_err(|text| format!("config.worktree cannot be read: {text}"))?;
        own_entries = parse_entries(&out);
    }
    // The files named by `include.path` and `includeIf.*.path`, whatever
    // their condition says here (it may be true where git runs).
    let base = common;
    let mut files: Vec<(PathBuf, u32)> = include_targets(&direct, &base)
        .into_iter()
        .chain(include_targets(&own_entries, &git_dir))
        .map(|file| (file, 0))
        .collect();
    direct.extend(own_entries);
    let mut done: Vec<PathBuf> = Vec::new();
    while let Some((file, level)) = files.pop() {
        if done.contains(&file) {
            continue;
        }
        done.push(file.clone());
        if done.len() > MAX_INCLUDES || level >= MAX_INCLUDE_DEPTH {
            return Err("too many or too deeply nested config includes to check".to_owned());
        }
        if !file.exists() {
            // Git ignores an include that is not there.
            continue;
        }
        let Ok(out) = ask(&["config", "-f", &file.to_string_lossy(), "-z", "--list"]) else {
            return Err(format!("config include {} cannot be read", file.display()));
        };
        let inner = parse_entries(&out);
        let dir = file.parent().unwrap_or(&base).to_path_buf();
        files.extend(
            include_targets(&inner, &dir)
                .into_iter()
                .map(|f| (f, level + 1)),
        );
        direct.extend(inner);
    }
    all.extend(direct);
    // A status that looks inside submodules runs git in every gitlink of the
    // index, with or without a `.gitmodules` entry.
    let listing = match ask(&["ls-files", "-z", "--stage"]) {
        Ok(out) => out,
        // A bare repo has no index and no work tree: nothing to list.
        Err(text) if text.contains("must be run in a work tree") => return Ok(()),
        Err(text) => return Err(format!("the index could not be listed: {text}")),
    };
    for entry in listing.split(|byte| *byte == 0) {
        let entry = String::from_utf8_lossy(entry);
        let Some((head, path)) = entry.split_once('\t') else {
            continue;
        };
        if !head.starts_with("160000 ") {
            continue;
        }
        let inner = folder.join(path);
        if !inner.join(".git").exists() {
            // Not checked out: status does not go in.
            continue;
        }
        if depth >= MAX_DEPTH || *seen >= MAX_SUBMODULES {
            return Err("too many or too deeply nested submodules to check".to_owned());
        }
        *seen += 1;
        collect(&inner, setup, env_ok, depth + 1, seen, all)?;
    }
    Ok(())
}

fn make(folder: &Path) -> Command {
    not_on_ui_thread();
    let user = user();
    let hooks = hooks_dir();
    let env_ok = env_config_works();
    match read_local(folder, user, &hooks, env_ok) {
        Ok(local) => build(folder, &Setup::new(user, &hooks, false, &local), env_ok),
        Err(_) => refused(folder, "config-could-not-be-checked"),
    }
}

/// A git command that always fails with a clear message: used when the repo
/// cannot be checked, so the caller reports "unknown" and keeps its work.
fn refused(folder: &Path, why: &str) -> Command {
    let mut command = Command::new("git");
    command
        .arg(format!("--sugento-refused-{why}"))
        .current_dir(folder)
        .stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, NO_WINDOW);
    command
}

/// Does this git read `GIT_CONFIG_COUNT` (2.31 and later)? Older git would
/// ignore all of it, so there the same settings go in as `-c` as well.
fn env_config_works() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let text = plain(&["--version"], &std::env::temp_dir()).unwrap_or_default();
        let mut numbers = text
            .split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse::<u32>().ok());
        let (major, minor) = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
        // Unreadable: assume new, the common case.
        text.is_empty() || (major, minor) >= (2, 31)
    })
}

/// Adds every setting as `-c key=value`. `false` when a key holds an `=`:
/// git would split it at the wrong place, so it cannot be passed this way.
fn add_c(command: &mut Command, setup: &Setup) -> bool {
    if setup.config.iter().any(|(key, _)| key.contains('=')) {
        return false;
    }
    for (key, value) in &setup.config {
        command.arg("-c").arg(format!("{key}={value}"));
    }
    true
}

/// `env_ok` is whether this git reads the environment form (see
/// `env_config_works`); when not, a repo that cannot be passed as `-c` is
/// refused.
fn build(folder: &Path, setup: &Setup, env_ok: bool) -> Command {
    let mut command = Command::new("git");
    command.arg("--no-pager").current_dir(folder);
    if !env_ok && !add_c(&mut command, setup) {
        return refused(folder, "keys-with-an-equals-sign-on-old-git");
    }
    setup.apply(&mut command);
    command
}

/// A git command for a call that stays on this computer.
pub fn command(folder: &Path) -> Command {
    make(folder)
}

/// `git ls-remote <url of the remote>`. The repo's own config is not in play at all: the call
/// runs in an empty folder of the app's (no repo), with the URL read from the
/// repo's `remote.<name>.url` alone. So no `http.*`, `url.*.insteadOf`,
/// `credential.*`, `core.sshCommand`, proxy or include of the repo can steer
/// it; only the user's own global and system config applies. The caller adds
/// the ref names. A failure is treated by the caller as "unknown".
#[cfg_attr(test, allow(dead_code))]
pub fn ls_remote(folder: &Path, remote: &str) -> Command {
    not_on_ui_thread();
    ls_remote_with(user(), &hooks_dir(), folder, remote)
}

fn ls_remote_with(user: &User, hooks: &Path, folder: &Path, remote: &str) -> Command {
    let url = match remote_url(user, hooks, folder, remote) {
        Ok(url) => url,
        Err(why) => return refused(folder, why),
    };
    let mut command = neutral_with(user, hooks);
    command.args(["ls-remote", "--", &url]);
    command
}

fn remote_url(
    user: &User,
    hooks: &Path,
    folder: &Path,
    remote: &str,
) -> Result<String, &'static str> {
    let env_ok = env_config_works();
    let name_ok = !remote.is_empty()
        && remote
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    let local = match read_local(folder, user, hooks, env_ok) {
        Ok(local) if name_ok => local,
        _ => return Err("config-could-not-be-checked"),
    };
    // Only this one key of the repo is used.
    let mut read = build(folder, &Setup::new(user, hooks, false, &local), env_ok);
    read.args([
        "config",
        "--local",
        "--no-includes",
        "--get-all",
        &format!("remote.{remote}.url"),
    ]);
    // Exactly one URL; `pushurl` is never looked at.
    let url = match read.output() {
        Ok(out) if out.status.success() => single_line(&String::from_utf8_lossy(&out.stdout)),
        _ => None,
    };
    url.ok_or("no-single-remote-url")
}

/// Fetch the remote's actual HEAD, even after a default branch rename. As
/// with the first push, the network command runs in a private bare repo.
/// Share only the object store, never the project's config, refs or FETCH_HEAD.
pub fn fetch_head(folder: &Path) -> Option<String> {
    not_on_ui_thread();
    let hooks = hooks_dir();
    let url = remote_url(user(), &hooks, folder, "origin").ok()?;
    fetch_into_objects(folder, &url, neutral_with(user(), &hooks))
}

fn fetch_into_objects(folder: &Path, url: &str, mut fetch: Command) -> Option<String> {
    let sha = local_line(folder, &["rev-parse", "--verify", "HEAD^{commit}"]).ok()?;
    if !hex_id(&sha) {
        return None;
    }
    let common = local_line(folder, &["rev-parse", "--git-common-dir"]).ok()?;
    let objects = folder.join(common).join("objects").canonicalize().ok()?;
    let shadow = fresh_private();
    let bare = no_verbatim(&shadow.join("g"));
    let result = (|| {
        let format = if sha.len() == 64 { "sha256" } else { "sha1" };
        let init = neutral_with(user(), &hooks_dir())
            .args([
                "init",
                "-q",
                "--bare",
                "--template=",
                &format!("--object-format={format}"),
            ])
            .arg(&bare)
            .output()
            .ok()?;
        if !init.status.success() {
            return None;
        }
        // Advertise the checked-out commit so fetch only transfers missing history.
        std::fs::write(bare.join("HEAD"), format!("{sha}\n")).ok()?;
        fetch
            .env("GIT_DIR", &bare)
            .env("GIT_OBJECT_DIRECTORY", no_verbatim(&objects))
            .args([
                "fetch",
                "-q",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-auto-maintenance",
                "--",
                url,
                "HEAD",
            ]);
        crate::keep::run_fetch(fetch).ok()?;
        let fetched = std::fs::read_to_string(bare.join("FETCH_HEAD")).ok()?;
        let id = fetched.split_whitespace().next()?;
        hex_id(id).then(|| id.to_owned())
    })();
    let _ = std::fs::remove_dir_all(shadow);
    result
}

/// The same isolated fetch with a local fixture transport.
#[cfg(test)]
pub fn fetch_fixture(folder: &Path) -> Option<String> {
    let url = remote_url(user(), &hooks_dir(), folder, "origin").ok()?;
    fetch_into_objects(folder, &url, plain_for_tests(folder))
}

/// The one non-empty line of `text`; `None` for none or for more than one.
fn single_line(text: &str) -> Option<String> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines.next()?;
    lines.next().is_none().then(|| first.to_owned())
}

/// A git for a network call, run in an empty folder of the app's: no repo, so
/// none of a repo's config.
fn neutral_with(user: &User, hooks: &Path) -> Command {
    let mut command = build(
        hooks,
        &Setup::new(user, hooks, true, &Local::default()),
        env_config_works(),
    );
    if let Some(above) = hooks.parent() {
        // Git must not look for a repo above the empty folder.
        command.env("GIT_CEILING_DIRECTORIES", above);
    }
    command
}

/// Which GitHub repo each of the app's repo folders is. `Some(slug)` pins every
/// `gh` call in that folder to `owner/name` (through `GH_REPO`), `None` refuses
/// them (the folder has no recorded GitHub repo). A folder that is not listed
/// (the home folder, a folder `gh repo create` is about to use) is not pinned.
/// The slug comes from the app's own record, never from the repo's remotes: a
/// hostile remote URL cannot make the app list or merge pull requests of
/// another repo.
fn pins() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, Option<String>>> {
    static PINS: OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, Option<String>>>> =
        OnceLock::new();
    PINS.get_or_init(Default::default)
}

/// Records the GitHub repo (`owner/name`) of a folder for the `gh` calls.
pub fn pin(folder: &Path, slug: Option<String>) {
    if let Ok(mut map) = pins().lock() {
        map.insert(folder.to_path_buf(), slug);
    }
}

/// The `owner/name` that the repo's own `remote.origin.url` names, when that is
/// a single github.com address. Read once, when the app first records a repo;
/// after that the record is used, not the remote.
pub fn origin_slug(folder: &Path) -> Option<String> {
    let out = command(folder)
        .args([
            "config",
            "--local",
            "--no-includes",
            "--get-all",
            "remote.origin.url",
        ])
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let url = lines.next()?;
    lines.next().is_none().then(|| github_slug(url)).flatten()
}

/// `owner/name` from `https://github.com/o/r(.git)`, `git@github.com:o/r.git`
/// or `ssh://git@github.com/o/r.git`; anything else is `None`.
fn github_slug(url: &str) -> Option<String> {
    let rest = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|prefix| url.strip_prefix(prefix))?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, name) = rest.split_once('/')?;
    for part in [owner, name] {
        crate::add_repo::github_name(part).ok()?;
    }
    Some(format!("{owner}/{name}"))
}

/// The `gh` for the app's own `gh repo create` in a folder that has no GitHub
/// repo yet: not pinned and not refused, because the call makes the repo.
pub fn gh_for_create(folder: &Path) -> Command {
    not_on_ui_thread();
    gh_with(user(), &hooks_dir(), folder)
}

/// A `gh` command with the same environment, because `gh` runs git itself.
pub fn gh(folder: &Path) -> Command {
    not_on_ui_thread();
    let pinned = pins().lock().ok().and_then(|map| map.get(folder).cloned());
    if let Some(None) = pinned {
        // No recorded GitHub repo for this folder: nothing is asked of `gh`.
        let mut command = Command::new("gh");
        command
            .arg("--sugento-refused-no-recorded-github-repo")
            .current_dir(folder)
            .stdin(Stdio::null());
        return command;
    }
    let mut command = gh_with(user(), &hooks_dir(), folder);
    if let Some(Some(slug)) = pinned {
        // With the host, so the pin cannot land on another one.
        command.env("GH_REPO", format!("github.com/{slug}"));
    }
    command
}

fn gh_with(user: &User, hooks: &Path, folder: &Path) -> Command {
    let hooks = hooks.to_path_buf();
    // `gh` starts git itself: a repo that cannot be checked refuses the call.
    let local = match read_local(folder, user, &hooks, true) {
        Ok(local) if !local.rewrites => Some(local),
        _ => None,
    };
    let Some(local) = local else {
        let mut command = Command::new("gh");
        command
            .arg("--sugento-refused-config-could-not-be-checked")
            .current_dir(folder)
            .stdin(Stdio::null());
        return command;
    };
    let mut command = Command::new("gh");
    command.current_dir(folder);
    // No network for the git that `gh` starts: the calls of the app that go
    // through `gh` use the API only, and a push is made by the app itself
    // (`push_first_commit`). With every transport off no repo setting can
    // send a credential anywhere.
    Setup::new(user, &hooks, false, &local).apply(&mut command);
    command
}

/// A push that is ready to run: the command and the folders to remove after.
struct Push {
    command: Command,
    shadow: PathBuf,
    sha: String,
    branch: String,
}

/// Windows gives `\\?\C:\x` for a canonical path; git does not take that.
fn no_verbatim(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

fn hex_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// A branch name that is safe as a command argument.
fn plain_branch(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with(['-', '/', '.'])
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
}

fn local_line(folder: &Path, args: &[&str]) -> Result<String, String> {
    let out = command(folder)
        .args(args)
        .output()
        .map_err(|error| format!("Could not start git: {error}."))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    single_line(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| "git gave no answer".to_owned())
}

/// Pushes the repo's current commit to `url` (https only) without reading any
/// of the repo's config: the call runs in a new empty bare repo of the app's
/// own, whose `objects/info/alternates` names the repo's objects folder. Only
/// the commit id and the branch name come from the repo.
fn push_prepare(user: &User, hooks: &Path, folder: &Path, url: &str) -> Result<Push, String> {
    let sha = local_line(folder, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let branch = local_line(folder, &["symbolic-ref", "--short", "HEAD"])?;
    if !hex_id(&sha) || !plain_branch(&branch) {
        return Err("the repo's current commit or branch cannot be pushed".to_owned());
    }
    let common = local_line(folder, &["rev-parse", "--git-common-dir"])?;
    let objects = folder.join(common).join("objects");
    let objects = std::fs::canonicalize(&objects).map_err(|error| error.to_string())?;
    let shadow = fresh_private();
    let bare = no_verbatim(&shadow.join("g"));
    let env_ok = env_config_works();
    let mut init = neutral_with(user, hooks);
    init.args(["init", "-q", "--bare", "--template="])
        .arg(&bare);
    let done = init.output().map_err(|error| error.to_string())?;
    if !done.status.success() {
        let _ = std::fs::remove_dir_all(&shadow);
        return Err(String::from_utf8_lossy(&done.stderr).trim().to_owned());
    }
    let alternates = bare.join("objects").join("info");
    let wrote = std::fs::create_dir_all(&alternates).and_then(|()| {
        let text = objects.to_string_lossy().replace('\\', "/");
        let text = text.strip_prefix("//?/").unwrap_or(&text).to_owned();
        std::fs::write(alternates.join("alternates"), format!("{text}\n"))
    });
    if let Err(error) = wrote {
        let _ = std::fs::remove_dir_all(&shadow);
        return Err(error.to_string());
    }
    // The user's own helpers apply; `gh` is the helper for github.com, as it
    // is for the git that `gh` itself starts.
    let mut setup = Setup::new(user, hooks, true, &Local::default());
    setup.config.push((
        "credential.https://github.com.helper".to_owned(),
        "!gh auth git-credential".to_owned(),
    ));
    let mut command = build(hooks, &setup, env_ok);
    if let Some(above) = hooks.parent() {
        command.env("GIT_CEILING_DIRECTORIES", above);
    }
    command.env("GIT_DIR", &bare);
    command
        .args(["push", "--", url])
        .arg(format!("{sha}:refs/heads/{branch}"));
    Ok(Push {
        command,
        shadow,
        sha,
        branch,
    })
}

/// How long the push may take.
const PUSH_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// Pushes the first commit of a new GitHub repo, `https://github.com/<owner>/
/// <name>.git`, and records it in the repo as pushed (remote-tracking branch
/// and upstream). No repo config takes part in the push.
pub fn push_first_commit(folder: &Path, owner: &str, name: &str) -> Result<(), String> {
    not_on_ui_thread();
    for part in [owner, name] {
        crate::add_repo::github_name(part)?;
    }
    let url = format!("https://github.com/{owner}/{name}.git");
    let mut push = push_prepare(user(), &hooks_dir(), folder, &url)?;
    let result = run_push(&mut push.command);
    let _ = std::fs::remove_dir_all(&push.shadow);
    result?;
    // Local bookkeeping in the repo, so the work shows as pushed.
    let branch = &push.branch;
    let tracking = format!("refs/remotes/origin/{branch}");
    let merge = format!("refs/heads/{branch}");
    let _ = command(folder)
        .args(["update-ref", &tracking, &push.sha])
        .output();
    for (key, value) in [
        (format!("branch.{branch}.remote"), "origin".to_owned()),
        (format!("branch.{branch}.merge"), merge),
    ] {
        let _ = command(folder)
            .args(["config", "--local", &key, &value])
            .output();
    }
    Ok(())
}

fn run_push(command: &mut Command) -> Result<(), String> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("Could not start git: {error}."))?;
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < PUSH_WAIT => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "the push took longer than {} seconds",
                    PUSH_WAIT.as_secs()
                ));
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// For the tests of other modules, whose fixtures push to local remotes: plain
/// git, only without prompts. Never used outside tests.
#[cfg(test)]
pub fn plain_for_tests(folder: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(folder)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    command
}

#[cfg(test)]
mod tests;
