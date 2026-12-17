//! Sugento: a desktop app that runs a team of coding agents.
//!
//! You talk to one orchestrator per project. It hands work to a team lead per
//! repo, and each lead starts workers that do one task each in their own git
//! worktree. This file holds the app's state and what happens on each event.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod add_repo;
mod ambient;
mod base;
mod board;
mod build_clean;
mod card_design;
mod card_tools;
mod changes;
mod chatlog;
mod claude_files;
mod column_actions;
mod column_time;
#[cfg(windows)]
mod crash;
#[cfg(unix)]
mod crash_unix;
mod demo;
mod digest;
mod events;
mod focus;
mod github;
mod gpu;
mod heartbeat;
mod history;
mod icons;
mod keep;
mod last_run;
mod layout;
mod lock;
mod managed_seed;
mod map;
mod mcp;
mod metrics;
mod model;
mod outbox;
mod pace;
mod palette;
mod paste;
mod perf;
#[cfg(test)]
mod perf_tests;
mod plan_cache;
mod plan_view;
mod prompts;
mod question;
mod queue;
mod quiet;
mod quote;
mod rename;
mod resume;
mod retry;
mod review;
mod roles;
mod route;
mod runner;
mod safe_git;
mod seed;
mod select;
mod session;
mod setup;
mod shortcuts;
mod slow;
#[cfg(debug_assertions)]
mod smoke;
mod stage;
mod status;
mod status_card;
mod store;
mod stream;
mod style;
mod table;
mod thread_brief;
mod tracker;
mod ui;
#[cfg(test)]
mod ui_tests;
mod update;
mod usage;
#[cfg(test)]
mod volume_tests;
mod window_size;
mod words;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use iced::{Element, Subscription, Task, Theme};

use actions::Action;
use card_tools::Outcome;
use model::{
    Agent, AgentId, Card, Kind, MailId, ModelSpec, PrInfo, Project, Provider, Repo, Role, State,
    Who,
};
use roles::{Caller, Verb};
use route::Route;
use runner::{RunEvent, Tree, TurnRequest};

/// How long the dot on a map line travels.
const PULSE: Duration = Duration::from_millis(1400);
/// The screen is redrawn this often, which is what makes the map move.
const TICK: Duration = Duration::from_millis(33);
/// The `Message::Bench` step of the input probe (see `perf::probe`).
const PROBE: u32 = u32::MAX;
/// About one hour of ticks: how often the app seeds are looked at.
const HOUR_TICKS: u64 = 109_000;
/// The least time between two `gh pr list` starts for one repo: 10 seconds.
/// The timer asks every 5 seconds while something happens; an answer that
/// is younger than 10 seconds says the same, and GitHub allows 5,000 asks an
/// hour for all repos together.
const POLL_GAP: u64 = 10_000 / 33;
/// How long a kept folder goes without a new look when nothing happened: 5 minutes.
const KEPT_SWEEP: u64 = 300_000 / 33;
/// A `gh pr list` that has run this long (2 minutes) is taken as lost: its
/// flag is released so one hung call cannot stop a repo's polling.
const POLL_LOST: u64 = 120_000 / 33;

/// The last look at a merged card's folder: tick, time, and the other open
/// pull request it found (the folder was kept because of it).
#[derive(Clone, Copy)]
struct KeptLook {
    tick: u64,
    time: u64,
    other_pr: Option<u64>,
}
/// How many fast ticks one slow tick stands for. While nothing moves on the
/// screen the app ticks at most once a second (only when something is due,
/// see `pace`), and `ticks` still counts in fast steps, so every timer that
/// counts ticks keeps its length in seconds.
const SLOW_STEPS: u64 = 30;
const SLOW_TICK: Duration = Duration::from_millis(33 * SLOW_STEPS);
/// The time between two frames of a slide: about 60 a second.
const GLIDE: Duration = ambient::GLIDE;

/// A card's title as its card shows it: its emoji, if it has one, first.
fn card_title(card: &Card) -> String {
    if card.design.emoji.is_empty() {
        card.title.clone()
    } else {
        format!("{} {}", card.design.emoji, card.title)
    }
}

/// How many fast steps one tick stands for. Only real motion (flying cards,
/// sliding panes) needs the fast tick; slow motion asks for its own frames
/// (see `ambient`). A minimised window ticks slowly whatever moves on it.
fn beat_steps(fast_motion: bool, hidden: bool) -> u64 {
    if fast_motion && !hidden {
        1
    } else {
        SLOW_STEPS
    }
}

/// The longest a slow tick waits while a time on the screen shows minutes
/// that changed within the hour.
const MINUTE_WAIT: Duration = Duration::from_secs(10);
/// The longest a slow tick waits at all: older times show minutes or more.
const CALM_WAIT: Duration = Duration::from_secs(60);
/// The longest a slow tick waits while the app works in the background.
const DUTY_WAIT: Duration = Duration::from_secs(5);

/// How many steps from `ticks` until `crossed` next fires for `period`
/// and `offset`: at least one, at most `period`.
fn steps_to(ticks: u64, period: u64, offset: u64) -> u64 {
    let period = period.max(1);
    match (offset % period + period - ticks % period) % period {
        0 => period,
        steps => steps,
    }
}

/// Did the count pass a number that is `offset` more than a multiple of
/// `period` when it went from `before` to `after`? A slow tick jumps over
/// many counts, so a plain `ticks % period == offset` would miss it.
fn crossed(before: u64, after: u64, period: u64, offset: u64) -> bool {
    let upto = |x: u64| (x + period - offset) / period;
    upto(after) > upto(before)
}

/// A live process with no turn for this long is closed.
const LIVE_IDLE: Duration = Duration::from_secs(10 * 60);
/// At most this many live processes at once.
const LIVE_CAP: usize = 4;

type Lives = HashMap<(usize, AgentId), session::Live>;

/// What a turn that falls back to the per-turn runner gets for tools: a new
/// token, with the same repo servers as the closed live process had.
fn fresh_pass(
    server: mcp::Server,
    owner: mcp::Owner,
    role: Role,
    provider: Provider,
    project_config: Option<String>,
) -> session::Fresh {
    Box::new(move || {
        let mut pass = match provider {
            Provider::Codex => server.pass_codex(owner, role),
            _ => server.pass(owner, role),
        }
        .ok()?;
        if let Some(config) = project_config {
            pass.add_project(&config).ok()?;
        }
        Some(pass)
    })
}

/// May `now` on a tell cut the target: from above, never from below or aside.
fn sends_down(from: &Role, to: &Role) -> bool {
    match (from, to) {
        (Role::Chief, Role::Lead { .. } | Role::Worker { .. }) => true,
        (Role::Lead { repo }, Role::Worker { repo: other, .. }) => repo == other,
        _ => false,
    }
}

/// Takes a live session out and ends it (`halt` for a Stop or the app's
/// exit, `close` for the rest). Its tree is listed as ending, so the next
/// start waits until the killed process is really gone.
fn end_live(
    lives: &mut Lives,
    ending: &mut Vec<((usize, AgentId), Tree)>,
    key: (usize, AgentId),
    halt: bool,
) {
    let Some(live) = lives.remove(&key) else {
        return;
    };
    if halt {
        live.halt();
    } else {
        live.close();
    }
    ending.retain(|(_, tree)| !tree.gone());
    ending.push((key, live.tree()));
}

/// Closes live processes that had no turn for `idle`, and then the longest
/// idle ones until at most `keep` are left. A process with a turn running is
/// never closed here. Not a Stop: no agent is marked.
fn close_idle_lives(
    lives: &mut Lives,
    ending: &mut Vec<((usize, AgentId), Tree)>,
    turns: &HashMap<(usize, AgentId), Turn>,
    idle: Duration,
    keep: usize,
) -> Vec<(usize, AgentId)> {
    let mut waiting: Vec<((usize, AgentId), Duration)> = lives
        .iter()
        .filter(|(key, _)| !turns.contains_key(key))
        .filter_map(|(key, live)| Some((*key, live.idle_for()?)))
        .collect();
    waiting.sort_by_key(|(_, quiet)| std::cmp::Reverse(*quiet));
    let mut closed = Vec::new();
    for (key, quiet) in waiting {
        if quiet >= idle || lives.len() > keep {
            end_live(lives, ending, key, false);
            closed.push(key);
        }
    }
    closed
}

/// A second Escape this soon after the first stops the open agent.
const ESC_AGAIN: Duration = Duration::from_secs(2);
/// How long the "a worker is born" effect on the map lasts.
const BIRTH: Duration = Duration::from_millis(2500);
/// Seconds into that effect at which the new card lands on the board.
const LAND: f32 = 1.45;
/// Seconds after its start that a new worker's spark leaves its lead.
const DIVE: f32 = 0.78;
/// Seconds a moving card's spark flies before the card opens.
const HOP: f32 = 0.35;
/// Seconds a moving card takes to shrink into a spark before it flies.
pub const SHRINK: f32 = 0.3;
/// How long a card stays lit after it appears or changes column.
const GLOW: Duration = Duration::from_millis(3200);
/// How long the card popup takes to slide in.
/// Empty room around the boards (sideways, up and down), so the view can
/// be dragged a little past them but never far away.
pub const SLACK: (f32, f32) = (320.0, 160.0);

/// Paints the window's title bar in the app's own dark colour (Windows 11;
/// older systems ignore it).
#[cfg(windows)]
fn tint_title_bar(window: &dyn iced::window::Window) {
    use raw_window_handle::RawWindowHandle;
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            window: isize,
            attribute: u32,
            value: *const u32,
            size: u32,
        ) -> i32;
    }
    let Ok(handle) = window.window_handle() else {
        return;
    };
    if let RawWindowHandle::Win32(win) = handle.as_raw() {
        crash::observe_session_end(win.hwnd);
        // Border, bar and title text, each as 0x00BBGGRR.
        for (attribute, color) in [
            (34u32, 0x0032_241Eu32),
            (35, 0x0014_0E0B),
            (36, 0x00C8_BEB4),
        ] {
            // SAFETY: the handle is this app's live window, and the value
            // is a 4-byte colour, as the call expects.
            unsafe {
                DwmSetWindowAttribute(win.hwnd.get(), attribute, &color, 4);
            }
        }
    }
}

/// The board view's resting place: the boards in the window, the empty
/// room out of sight.
/// The tick at which `--demo --born` sets the columns up.
const BORN_TICK: u64 = 300;

/// One press of − or + on a repo's worker limit. Auto (0) goes to 1 on +,
/// and − stops at 1: Auto is its own choice, not a step below 1.
fn workers_step(now: usize, step: i32) -> usize {
    match now {
        0 if step > 0 => 1,
        0 => 0,
        n => (n as i32 + step).clamp(1, 20) as usize,
    }
}

/// The value that follows `name` on the command line.
fn argument(name: &str) -> Option<String> {
    let mut args = std::env::args().skip_while(move |arg| arg != name);
    args.nth(1)
}

fn home(skip: f32) -> iced::widget::scrollable::AbsoluteOffset {
    iced::widget::scrollable::AbsoluteOffset {
        x: SLACK.0,
        y: SLACK.1 + skip,
    }
}

const POPUP: Duration = Duration::from_millis(260);
/// The window icon: 64 by 64 pixels, four bytes each.
const ICON: &[u8] = include_bytes!("../assets/logo/icon-64.rgba");

/// On a Mac or Linux, an app started from the dock or the app menu gets a
/// short list of program folders, without the ones where git, gh and the
/// coding tools usually live. This asks the user's own shell for its list.
#[cfg(unix)]
fn fix_path() {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned());
    let found = std::process::Command::new(shell)
        .args(["-ilc", "printf '%s' \"$PATH\""])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    if let Ok(output) = found
        && output.status.success()
        && let Ok(path) = String::from_utf8(output.stdout)
        && let Some(path) = path.lines().last()
        && path.contains('/')
    {
        // Safe: nothing else runs yet; this is the first thing `main` does.
        unsafe { std::env::set_var("PATH", path) };
    }
}

/// On Windows a program gets the list of program folders of whoever started
/// it. Started from an installer or a browser that was opened before a tool
/// was installed, that list is old and the tool looks missing. This adds the
/// folders Windows has on record now.
#[cfg(windows)]
fn fix_path() {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let recorded = |root, key: &str| -> Vec<String> {
        registry_path(root, key)
            .unwrap_or_default()
            .split(';')
            .map(|folder| expand(folder.trim()))
            .filter(|folder| !folder.is_empty())
            .collect()
    };
    let mut folders: Vec<String> = std::env::var("PATH")
        .unwrap_or_default()
        .split(';')
        .filter(|folder| !folder.is_empty())
        .map(str::to_owned)
        .collect();
    let known = |folders: &[String], folder: &str| {
        let plain = folder.trim_end_matches('\\');
        folders
            .iter()
            .any(|have| have.trim_end_matches('\\').eq_ignore_ascii_case(plain))
    };
    for (root, key) in [
        (
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ),
        (HKEY_CURRENT_USER, "Environment"),
    ] {
        for folder in recorded(root, key) {
            if !known(&folders, &folder) {
                folders.push(folder);
            }
        }
    }
    // Safe: nothing else runs yet; this is the first thing `main` does.
    unsafe { std::env::set_var("PATH", folders.join(";")) };
}

/// The `Path` value of a registry key as it is stored, with names such as
/// `%USERPROFILE%` not filled in. Read in place: starting `reg.exe` for it,
/// twice, held the window back by 0.1 to 1 s at every start.
#[cfg(windows)]
fn registry_path(root: windows_sys::Win32::System::Registry::HKEY, key: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, name) = (wide(key), wide("Path"));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let read = |buffer: &mut [u16], bytes: &mut u32| {
        // SAFETY: both names end in a 0; the buffer holds `bytes` bytes, or
        // is null to ask for the size alone.
        unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                flags,
                std::ptr::null_mut(),
                if buffer.is_empty() {
                    std::ptr::null_mut()
                } else {
                    buffer.as_mut_ptr().cast()
                },
                bytes,
            )
        }
    };
    let mut bytes = 0;
    if read(&mut [], &mut bytes) != ERROR_SUCCESS {
        return None;
    }
    // The value may grow between the two reads: ask again with its new size.
    for _ in 0..3 {
        let mut buffer = vec![0u16; (bytes as usize).div_ceil(2).max(1)];
        bytes = (buffer.len() * 2) as u32;
        match read(&mut buffer, &mut bytes) {
            ERROR_SUCCESS => {
                buffer.truncate(bytes as usize / 2);
                while buffer.last() == Some(&0) {
                    buffer.pop();
                }
                return Some(String::from_utf16_lossy(&buffer));
            }
            ERROR_MORE_DATA => {}
            _ => return None,
        }
    }
    None
}

/// Fills in names such as `%USERPROFILE%` in a folder from the registry.
#[cfg(windows)]
fn expand(folder: &str) -> String {
    let mut out = String::new();
    let mut parts = folder.split('%');
    if let Some(first) = parts.next() {
        out.push_str(first);
    }
    let mut name = true;
    for part in parts {
        match (name, std::env::var(part)) {
            (true, Ok(value)) => out.push_str(&value),
            (true, Err(_)) => {
                out.push('%');
                out.push_str(part);
                out.push('%');
            }
            (false, _) => out.push_str(part),
        }
        name = !name;
    }
    out
}

static EXIT_REASON: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// Shared with the Windows demo crash probe, which stops before opening a window.
fn lock_and_record(folder: Option<PathBuf>) -> Result<Option<lock::Lock>, String> {
    // `--demo` saves nothing, so it needs no lock.
    let demo = std::env::args().any(|arg| arg == "--demo");
    let taken = folder
        .filter(|_| !demo)
        .map(|f| lock::acquire(&f))
        .transpose()?;
    let lock = match taken {
        Some(lock::Taken::Without(text)) => {
            // Shown in the app after it starts.
            let _ = lock::NOTICE.set(text);
            None
        }
        Some(taken) => taken.lock(),
        None => None,
    };
    // Windows records crashes even when we cannot own the exit log (#491).
    #[cfg(windows)]
    crash::install(lock.is_some());
    #[cfg(unix)]
    if lock.is_some() {
        crash_unix::install();
    }
    Ok(lock)
}

fn main() -> iced::Result {
    perf::start();
    // The crash watcher is this exe too: it must not open a window.
    #[cfg(windows)]
    if let Some(code) = crash::watcher() {
        std::process::exit(code);
    }
    // The speed tools only make sense on the demo data: refuse to start
    // before anything real (data folder, lock, agents) is touched.
    if let Some(problem) = demo::speed_flags_problem(&std::env::args().collect::<Vec<_>>()) {
        eprintln!("{problem}");
        std::process::exit(2);
    }
    fix_path();
    perf::mark("PATH fixed");
    // Reads the user's git settings in the background, so no UI-thread call
    // finds the read still to do (a slow git would freeze the window).
    safe_git::prefetch();
    // Debug builds only: see src/smoke.rs.
    #[cfg(debug_assertions)]
    if let Some(code) = smoke::run(&std::env::args().collect::<Vec<_>>()) {
        // Saves are written on their own thread: none is cut off.
        store::finish();
        std::process::exit(code);
    }
    update::tidy();
    // `sugento --path` prints where the app looks for git, gh and the
    // coding tools: for finding out why a tool shows as missing.
    if std::env::args().any(|arg| arg == "--path") {
        println!("{}", std::env::var("PATH").unwrap_or_default());
        return Ok(());
    }
    // `sugento --self-update` updates without opening the window.
    if std::env::args().any(|arg| arg == "--self-update") {
        match update::check() {
            Ok(Some(release)) => match update::install(&release, false) {
                Ok(()) => println!("Updated to {}.", release.version),
                Err(error) => println!("Update failed: {error}"),
            },
            Ok(None) => println!("Sugento {} is the latest version.", update::CURRENT),
            Err(error) => println!("{error}"),
        }
        return Ok(());
    }
    // Checks Vulkan while the app starts, to set up only it (#527).
    gpu::start();
    // The grammars for coloured code, read while the window opens.
    ui::chat::warm();
    // Likewise the fonts, so `boot` does not wait for them.
    drop(ui::warm_fonts());
    // One app for each data folder.
    let folder = store::folder();
    eprintln!(
        "Sugento data folder: {}",
        folder
            .as_ref()
            .map_or("none".into(), |f| f.display().to_string())
    );
    let _lock = match lock_and_record(folder) {
        Ok(lock) => lock,
        Err(message) => {
            eprintln!("{message}");
            // Tests set this so the refusal does not wait for a click. After
            // "Close" in the update question the user has already read why,
            // so one dialog is enough (#534).
            if std::env::var_os("SUGENTO_NO_DIALOG").is_none()
                && message != words::UPDATE_STILL_SAVING
            {
                rfd::MessageDialog::new()
                    .set_title("Sugento")
                    .set_description(&message)
                    .show();
            }
            return Ok(());
        }
    };
    // A copy running without the lock must leave the owner's log alone.
    if let Some(owner) = &_lock {
        // Read before this run's start line goes in.
        if let Some(folder) = store::folder() {
            last_run::remember(&folder);
        }
        store::start_exit_log(owner);
        slow::watch();
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let reason = info.location().map_or_else(
                || "panic: unknown location".into(),
                |loc| {
                    // Absolute dependency paths can include a private home directory.
                    let file = loc.file().rsplit(['/', '\\']).next().unwrap_or("unknown");
                    format!("panic: {file}:{}", loc.line())
                },
            );
            store::log_exit(&reason);
            // The newest save is whole data: write it before the app goes.
            store::finish_within(std::time::Duration::from_secs(2));
            before(info);
        }));
    }
    // The window is drawn from this thread; safe_git checks it in debug builds.
    safe_git::mark_ui_thread();
    #[cfg(windows)]
    window_size::windows::watch_creation();
    perf::mark("window opens");
    let result = iced::application(App::boot, App::update, App::view)
        .title("Sugento")
        .theme(App::theme)
        .subscription(App::subscription)
        .window(iced::window::Settings {
            // Windows guards physical sizes during creation. Elsewhere
            // defer custom sizes until fit() knows the display scale.
            #[cfg(windows)]
            size: window_size::requested(),
            #[cfg(not(windows))]
            size: window_size::START,
            // Closing goes through `Message::Quit`, which stops the agents.
            exit_on_close_request: false,
            min_size: Some(window_size::MIN),
            // Fit the outer frame to the work area before showing it.
            visible: !cfg!(windows),
            max_size: Some(window_size::largest(1.0)),
            icon: iced::window::icon::from_rgba(ICON.to_vec(), 64, 64).ok(),
            ..iced::window::Settings::default()
        })
        .antialiasing(true)
        .scale_factor(App::scale)
        .run();
    // The window is gone; the last save is written before the folder lock
    // is let go, so the next start reads it.
    store::finish();
    #[cfg(windows)]
    window_size::windows::stop_watching();
    // iced can also return without either of our explicit exit tasks.
    if _lock.is_some() {
        match &result {
            Ok(()) => store::log_exit(
                EXIT_REASON
                    .get()
                    .copied()
                    .unwrap_or("event loop ended: no app exit requested"),
            ),
            Err(error) => store::log_exit(match error {
                iced::Error::ExecutorCreationFailed(_) => "event loop failed: executor creation",
                iced::Error::WindowCreationFailed(_) => "event loop failed: window creation",
                iced::Error::GraphicsCreationFailed(_) => "event loop failed: graphics creation",
            }),
        }
    }
    #[cfg(windows)]
    crash::stop_watcher();
    result
}

/// A dot travelling between the orchestrator and one lead.
pub struct Pulse {
    project: usize,
    lead: AgentId,
    /// True when the message goes from the orchestrator down to the lead.
    down: bool,
    at: Instant,
}

/// A worker being started: a spark runs from the orchestrator through the
/// lead and drops onto the board, where the new card appears.
pub struct Birth {
    project: usize,
    lead: AgentId,
    card: u64,
    at: Instant,
}

/// What the middle of a project's page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// The map and the boards.
    Board,
    /// The plan and every GitHub issue, without leaving the app.
    Plan,
}

/// The border of a side pane, which can be dragged to resize the pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// The name of the scrolling area that holds the boards.
pub const BOARD: &str = "board";

/// How a card left its column.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Left {
    /// To another column: it shrinks into a spark and flies there.
    Moved,
    /// Merged: it celebrates in its place.
    Shipped,
    /// Its lead ended it: it shows the outcome in its place, then flies on.
    Ended(Outcome),
    /// Taken off the board: it shrinks away.
    Removed,
}

impl Left {
    /// Seconds an ended card stays to show its outcome before it leaves.
    /// A failed or cancelled one is calmer and shorter.
    pub fn hold(self) -> f32 {
        match self {
            Left::Ended(Outcome::Success) => 1.1,
            Left::Ended(_) => 0.9,
            _ => 0.0,
        }
    }
}

/// A card that just left a column: its outline fades away there.
pub struct Ghost {
    project: usize,
    repo: usize,
    column: u64,
    /// The column it went to; `None` when the card was taken off the board.
    to: Option<u64>,
    how: Left,
    card: u64,
    /// When the card last changed before it left, which decides its place
    /// in the old column.
    updated: u64,
    title: String,
    at: Instant,
    /// The title cut to one line of the flying card, for each width it was
    /// cut for. Cut once per flight, not on every frame (#471).
    fitted: std::cell::RefCell<Vec<(f32, std::sync::Arc<str>)>>,
}

/// How long a leaving card's outline takes to fade.
const GHOST: Duration = Duration::from_millis(1750);
/// Seconds a card takes to slide into a new column.
const ARRIVE: f32 = 0.5;
/// The tick at which `--demo --ended` ends its cards.
const END_AT: u64 = 240;

/// The new-project form.
pub struct Form {
    pub name: String,
    pub repos: Vec<String>,
    pub chief: String,
    pub workers: String,
    pub full_access: bool,
    pub error: Option<String>,
    /// Which setup step is on screen: tools, repos, team, first task.
    pub step: usize,
    /// What each repo folder turned out to be.
    pub checks: Vec<setup::RepoCheck>,
    /// Only results for the latest folder edit or retry may enable Next.
    pending_check: Option<u64>,
    /// The first request for the orchestrator.
    pub first: String,
    /// The user picked models by hand, so do not change them for them.
    pub touched: bool,
    /// The team step shows the two model pickers, not the recommended team.
    pub show_models: bool,
}

impl Form {
    /// Both the selection in the form and the message sent come from here.
    fn first_task(&self) -> &str {
        match self.first.trim() {
            "" => words::STARTERS[0],
            typed => typed,
        }
    }

    fn repo_problem(&self) -> Option<String> {
        if self.pending_check.is_some() {
            return Some(words::CHECKING.to_owned());
        }
        setup::repos_ok(&self.checks).err().or_else(|| {
            self.name
                .trim()
                .is_empty()
                .then(|| words::NAME_REQUIRED.to_owned())
        })
    }

    /// Did the user type or pick anything yet?
    pub fn has_input(&self) -> bool {
        let fresh = Form::default();
        self.step > 0
            || self.touched
            || !self.name.is_empty()
            || !self.first.is_empty()
            || self.repos.iter().any(|r| !r.is_empty())
            || self.repos.len() != fresh.repos.len()
            || self.full_access
    }
}

impl Default for Form {
    fn default() -> Self {
        Self {
            name: String::new(),
            repos: vec![String::new()],
            chief: "claude:fable".to_owned(),
            workers: "claude:haiku, claude:sonnet".to_owned(),
            full_access: false,
            error: None,
            step: 0,
            checks: vec![setup::RepoCheck::Empty],
            pending_check: None,
            first: String::new(),
            touched: false,
            show_models: false,
        }
    }
}

/// A row of the settings that saves by itself when it is changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Row {
    Parallel,
    ChiefCheck,
    LeadCheck,
    QuietMinutes,
    Mode,
    Access,
    Tools,
    Live,
    FixTries,
    Report,
    Columns,
    Usage,
    OldChat,
    Zoom,
    BoardZoom,
    Profile,
    Motion,
    Outside,
}

/// The field that was saved last.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Saved {
    Name,
    Goal,
    Decisions,
    Chief,
    Workers,
    Reviewer,
    /// A repo row, by the repo's path.
    Repo(PathBuf),
    Row(Row),
}

/// What a message saves, if it does.
fn saved_by(message: &Message, confirming_reset: bool) -> Option<Saved> {
    let row = match message {
        Message::Parallel(_) => Row::Parallel,
        Message::ChiefCheck(_) => Row::ChiefCheck,
        Message::LeadCheck(_) => Row::LeadCheck,
        Message::QuietMinutes(_) => Row::QuietMinutes,
        Message::SetMode(_) => Row::Mode,
        Message::ToggleAccess => Row::Access,
        Message::ToggleProjectTools => Row::Tools,
        Message::ToggleLiveSession => Row::Live,
        Message::FixTries(_) => Row::FixTries,
        Message::ReportEvery(_) => Row::Report,
        Message::LaneMove(..)
        | Message::LaneToggle(_)
        | Message::LaneRemove(_)
        | Message::LaneAdd(_) => Row::Columns,
        Message::LanesReset if confirming_reset => Row::Columns,
        Message::ToggleUsage => Row::Usage,
        Message::ToggleOldChat => Row::OldChat,
        Message::Zoom(_) => Row::Zoom,
        Message::BoardZoom(_) => Row::BoardZoom,
        Message::SetProfile(_) => Row::Profile,
        Message::ToggleMotion => Row::Motion,
        Message::ToggleOutside => Row::Outside,
        _ => return None,
    };
    Some(Saved::Row(row))
}

/// The text fields of the settings page, until the user saves them.
/// One repo's app seed line in the settings.
#[derive(Default, Clone, Debug)]
pub struct SeedInfo {
    /// A build command is known for the repo.
    pub offered: bool,
    pub status: String,
}

pub struct Settings {
    pub name: String,
    pub chief: String,
    pub workers: String,
    pub error: Option<String>,
    /// Which field was saved last, so "Saved" shows beside that one only.
    pub saved: Option<Saved>,
    /// Repo names being typed, by repo path, until the user saves them.
    pub repo_names: BTreeMap<PathBuf, String>,
    /// The delete button was pressed once; the next press deletes.
    pub confirm_delete: bool,
    /// Column names being typed, by column id, until the user saves them.
    pub column_names: BTreeMap<u64, String>,
    /// A folder to seed being typed, by repo index, until it is added.
    pub seed_typed: BTreeMap<usize, String>,
    /// The reset button was pressed once; the next press resets.
    pub confirm_reset: bool,
    /// Bytes the build folders of ended workers hold; None until counted,
    /// Some(None) when the count failed.
    pub build_bytes: Option<Option<u64>>,
    /// 'Free now' was pressed once; the next press frees.
    pub confirm_free: bool,
    /// What the last 'Free now' did.
    pub free_note: String,
    /// Which page of the settings is open.
    pub page: usize,
    /// The repo (by index) whose consent box for the app seed is open.
    pub seed_consent: Option<(usize, String)>,
    /// What the repo rows show about the app seed, by repo index, looked up
    /// when the page opens and now and then, never when it is drawn.
    pub seed_info: Vec<SeedInfo>,
    /// The project brief being edited.
    pub brief: BriefTyped,
}

/// The project goal and decisions as the user edits them in Settings. Until
/// the user types, each shows what the project has, so a decision the
/// orchestrator writes meanwhile shows at once.
#[derive(Default, Clone, Debug)]
pub struct BriefTyped {
    pub goal: Option<String>,
    pub decisions: Option<thread_brief::DecisionDraft>,
}

impl BriefTyped {
    fn lines(&mut self, project: Option<&Project>) -> &mut Vec<String> {
        &mut self
            .decisions
            .get_or_insert_with(|| {
                project.map_or_else(Default::default, thread_brief::DecisionDraft::new)
            })
            .lines
    }

    fn goal_dirty(&self, project: &Project) -> bool {
        self.goal.as_ref().is_some_and(|goal| {
            thread_brief::one_line(goal, thread_brief::GOAL_CHARS) != project.goal
        })
    }

    fn decisions_dirty(&self) -> bool {
        self.decisions
            .as_ref()
            .is_some_and(thread_brief::DecisionDraft::dirty)
    }
}

/// Deletes the file of each image taken out of the box without being sent.
/// Images that were never saved have no file yet, so nothing happens.
fn discard_unsent(images: &[paste::PastedImage]) {
    let paths: Vec<PathBuf> = images.iter().filter_map(|i| i.saved.clone()).collect();
    discard_images(&paths);
}

/// Deletes the saved image files of a held message that is gone for good.
fn discard_images(paths: &[PathBuf]) {
    if let Some(folder) = store::folder().map(|folder| folder.join("images")) {
        for path in paths {
            paste::discard(path, &folder);
        }
    }
}

/// What a button on a held message does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HeldAct {
    Steer,
    Edit,
    Delete,
    Resume,
}

#[derive(Debug, Clone)]
pub enum Message {
    Tick,
    /// A slow tick that `pace` let through: it counts every second since
    /// the last tick, however many were skipped (#526).
    Beat,
    /// The Dismiss button of the away digest.
    DismissDigest,
    /// The window's close button.
    Quit,
    /// Show one repo's board big (`Some`) or all boards (`None`).
    Focus(Option<usize>),
    OpenCard(u64),
    ClosePopup,
    /// Open the chat with an agent and close any popup.
    ChatWith(AgentId),
    /// Answer an agent that is waiting for the user, straight from its card.
    Answer(AgentId, String),
    /// A button on a question: the agent, the question, the button.
    Choose(AgentId, u64, usize),
    /// Try again after a failed or unfinished turn.
    Retry(AgentId),
    /// Retry on the agent's last answer: its user message goes out again and
    /// the answer, by entry id, is set aside (#34).
    RetryAnswer(AgentId, u64),
    /// Edit on the user's last message, by entry id: its words, quote and
    /// images go back in the box (#18).
    EditSent(AgentId, u64),
    /// A look at the cards' folders is done.
    Folders(Vec<(PathBuf, status::Seen)>),
    OpenSettings,
    CloseSettings,
    SetName(String),
    SetRepoName(usize, String),
    SaveRepoName(usize),
    SaveSettings,
    /// The project brief in Settings: the goal and the decisions typed, a
    /// decision taken out, and the Save of each.
    BriefGoal(String),
    BriefDecision(usize, String),
    BriefRemove(usize),
    SaveGoal,
    SaveDecisions,
    ToggleAccess,
    /// Whether workers also get their repo's `.mcp.json`.
    ToggleProjectTools,
    ToggleLiveSession,
    /// Ends the running turn of a live session, keeps the process.
    Interrupt(AgentId),
    /// The user's yes to a repo's `.mcp.json`: the repo folder and SHA-256.
    ApproveMcp(PathBuf, String),
    /// The repo's `.claude` skills, commands and agents: path and each file's SHA-256.
    ApproveClaude(PathBuf, std::collections::BTreeMap<String, String>),
    /// Show all of a long `.mcp.json` before it can be approved: its hash.
    ShowMcp(String),
    /// The current segment stays focusable but must not repeat its action.
    AlreadyChosen,
    SetMode(model::Mode),
    Parallel(i32),
    /// Change how many workers one repo's lead may run at once. It stays
    /// at 1 or more; `RepoWorkersAuto` lets the team lead decide.
    RepoWorkers(usize, i32),
    /// Let one repo's team lead decide how many workers it runs.
    RepoWorkersAuto(usize),
    /// Switch copying build folders into new worker folders, for one repo.
    RepoSeed(usize),
    /// Also seed from other worker folders, for one repo.
    RepoSeedWorkers(usize),
    /// The app-managed seed: the switch (off asks first), and the box's
    /// two answers.
    RepoManagedSeed(usize),
    ManagedSeedAllow(usize),
    ManagedSeedCancel,
    /// The consent text, made off the window thread (it reads the disk).
    SeedConsent(usize, Option<String>),
    /// The app seed lines of the settings, read off the window thread.
    SeedInfoRead(Vec<SeedInfo>),
    /// Text typed in the "folder to copy" box of one repo.
    SeedFolderTyped(usize, String),
    /// Add the typed folder to the repo's list.
    SeedFolderAdd(usize),
    /// Remove the folder at this place in the repo's list.
    SeedFolderRemove(usize, usize),
    FixTries(i32),
    /// The progress report interval, in steps of 5 minutes.
    ReportEvery(i32),
    /// Change how often the orchestrator checks the leads.
    ChiefCheck(i32),
    /// Change how often the leads check their workers.
    LeadCheck(i32),
    /// Change how long a worker may be quiet before it is nudged.
    QuietMinutes(i32),
    /// A lead's check, with the repo's issues from GitHub.
    HeartbeatIssues(
        usize,
        AgentId,
        Vec<heartbeat::Finding>,
        Result<Vec<github::Issue>, String>,
    ),
    Zoom(i32),
    /// The board zoom, in steps of 10%, like Ctrl and the mouse wheel.
    BoardZoom(i32),
    AddRepo,
    RepoAdded(Option<PathBuf>),
    /// Pick another folder for one repo.
    ChangeFolder(usize),
    /// Take back a repo the orchestrator added, by its team lead.
    UndoRepo(AgentId),
    /// Undo of a repo, again once its stopped lead is gone, in project `.0`.
    /// The project is named by its key: its index may have changed.
    UndoAfter(u64, AgentId),
    /// Finished repo folders an earlier run left unrecorded, found at start.
    HalfMade(Vec<add_repo::Pending>),
    /// The folder picked for a repo (project, repo).
    FolderChanged(usize, usize, Option<PathBuf>),
    DeleteProject,
    SelectProject(usize),
    /// Jump from the sidebar to a pending question without a board card.
    OpenQuestion(usize, AgentId),
    /// "+N more" (or "Show less") under the status strip above the chat.
    StripMore,
    /// Open a project and show only one of its repos.
    SelectRepo(usize, usize),
    NewProject,
    FormName(String),
    FormRepo(usize, String),
    FormAddRepo,
    FormRemoveRepo(usize),
    FormBrowse(usize),
    FormBrowsed(usize, Option<PathBuf>),
    /// Look at the picked repo folders again, after the user fixed one.
    FormRecheck,
    FormChecked(u64, Vec<setup::RepoCheck>),
    FormChief(String),
    FormShowModels,
    FormToggleAccess,
    FormCreate,
    FormCancel,
    FormStep(usize),
    FormToggleWorker(String),
    FormFirst(String),
    /// Make the project and send the first request in one go.
    FormCreateStart,
    CheckTools,
    ToolsChecked(Vec<(&'static str, setup::ToolState)>),
    /// The first look at the `origin` of repos that had no record yet.
    OriginsLooked(Vec<(PathBuf, String)>),
    StartDemo,
    ExitDemo,
    DismissLockNotice,
    /// The Esc key: closes whatever is open on top.
    Escape,
    /// A keyboard shortcut (Ctrl, or Cmd on a Mac, and a key).
    Shortcut(shortcuts::Shortcut),
    /// Something in the command palette (Ctrl+K).
    Palette(palette::Msg),
    /// Show or hide the list of shortcuts.
    Help,
    /// Tab (or Shift+Tab, `true`) moves the keyboard focus on.
    Tab(bool),
    /// Mouse moves and buttons anywhere in the window: for dragging the
    /// board with the middle button and for resizing the side panes.
    Mouse(iced::mouse::Event),
    /// Ctrl was pressed or let go.
    Ctrl(bool),
    /// The mouse wheel turned by this many lines. With Ctrl held it zooms the boards.
    Wheel(f32),
    /// A lane scrolled down. The plain board combines all repos (None).
    LaneScrolled(Option<usize>, u64, f32),
    /// Collapse a column (`true`) or open it again.
    FoldColumn(u64, bool),
    /// Scroll the boards sideways to here.
    JumpTo(f32),
    /// Turn board animations off or on.
    ToggleMotion,
    /// Open a page of the settings.
    SettingsPage(usize),
    /// Pick the model of the orchestrator and leads; saved at once.
    PickChief(String),
    /// Add or drop a worker model; saved at once.
    ToggleWorker(String),
    /// The model of every reviewer; an empty text means "automatic".
    ReviewerModel(String),
    /// Zoom the boards so that all of them fit in the window.
    FitBoard,
    /// The conversation on a card's pull request arrived.
    PrTalk(u64, Vec<(String, String)>),
    /// Something was typed or moved in the message box.
    Edit(iced::widget::text_editor::Action),
    /// Fold or unfold a group of steps in the chat.
    ToggleSteps(AgentId, usize),
    /// The new chat rows were scrolled: how far from the newest, and how tall
    /// the chat is.
    ChatScrolled(f32, f32),
    /// One of the new chat rows came out this tall.
    ChatMeasured(AgentId, ui::chat::Key, f32),
    /// Something inside the new chat.
    Chat(ui::chat::Event),
    /// Show the boards or the plan and issues.
    ShowPage(Page),
    /// The issues of the repo in this folder arrived.
    Issues(PathBuf, Result<github::Listed, String>),
    /// The Plan tab's Refresh button.
    RefreshPlan,
    /// Open the popup of the orchestrator or a team lead.
    OpenAgent(AgentId),
    /// Pick the orchestrator's model from its popup; saved at once.
    QuickChief(String),
    QuickLead(AgentId, Option<String>),
    /// Add or drop a worker model from the orchestrator's popup.
    QuickWorker(String),
    /// Fold or unfold the open project's list of repos.
    ToggleTree,
    /// A screen frame passed while something slides; only redraws.
    Frame,
    /// One step of the `--demo --big --bench` speed script.
    Bench(u32),
    /// A filter, grouping or issue on the Plan tab was picked.
    Plan(plan_view::Msg),
    /// Show or fold the older cards of a done column.
    ToggleOlder(u64),
    /// Show or hide the archive under a done column.
    ToggleArchive(u64),
    ArchiveSearch(String),
    /// The user puts a finished card away, or brings it back.
    ArchiveCard(u64, bool),
    /// The model search changed.
    ModelSearch(String),
    /// The look for a newer release came back.
    UpdateFound(Result<Option<update::Release>, String>),
    /// Look for a newer release now.
    CheckUpdate,
    /// The refresh button: read GitHub again and look for a newer release.
    RefreshAll,
    /// Download the newer release and switch to it.
    UpdateNow,
    /// The update finished, or says why it could not.
    Updated(Result<(), String>),
    /// The subscriptions' usage was read.
    Usage(Vec<usage::ToolUsage>),
    /// A repo's Git LFS answer was found in the background: workers that
    /// waited for it can start.
    LfsKnown,
    /// Turn reading the subscriptions' usage on or off.
    ToggleUsage,
    /// Switch between the chat view and the one it replaces.
    ToggleOldChat,
    /// Show or hide the map with the orchestrator and team leads.
    ToggleMap,
    /// The window got a new size.
    Resized(iced::Size),
    /// The window got (true) or lost (false) the keyboard focus.
    WindowFocus(iced::window::Id, bool),
    /// The answer to "is the window minimised?", asked while it has no focus.
    Minimized(Option<bool>),
    /// Show or tuck away a side pane.
    TogglePane(Side),
    /// A pane folded to a rail was clicked: open it in full although the
    /// window is narrow, until it is tucked away or the window changes.
    Peek(Side),
    /// The board area was scrolled to here.
    BoardScrolled(iced::widget::scrollable::AbsoluteOffset),
    /// A side pane's border was grabbed.
    Grab(Side),
    /// Put a text on the clipboard.
    Copy(String),
    /// Put words in the orchestrator's chat box, with its General chat in
    /// view: the next step offered by an empty project, board or column.
    AskChief(String),
    /// Put words in the open chat's box: the next step of an empty chat.
    Suggest(String),
    /// The mouse or keys moved in a message's text (message, block).
    Select(u64, usize, iced::widget::text_editor::Action),
    /// A column's name as the user types it, by column id.
    LaneTitle(u64, String),
    LaneRename(u64),
    /// Move a column one place left (-1) or right (1).
    LaneMove(usize, i32),
    LaneToggle(usize),
    LanesReset,
    /// The user's Remove button on a column.
    LaneRemove(usize),
    /// The user adds a column of this kind.
    LaneAdd(Kind),
    /// Developer, not a coder, or let the AI decide.
    SetProfile(model::Profile),
    /// Open a web page in the user's browser.
    Open(String),
    /// A link of an agent's card (card id and the address), clicked by
    /// the user.
    OpenLink(u64, String),
    SelectAgent(AgentId),
    /// A map lead, its repo and the width available before opening chat.
    ShowLead(AgentId, usize, f32),
    /// Show or hide the threads of closed cards in the thread list.
    ArchivedThreads,
    /// Show one thread of the orchestrator chat.
    OpenThread(model::Thread),
    /// From a card's popup: the orchestrator chat, on that card's thread.
    TalkAboutCard(u64),
    /// Start (or end) choosing a card for one message of the user.
    MovePick(Option<u64>),
    /// Move the talk from this chat entry to the thread of this card.
    MoveTalk(u64, u64),
    /// New words in the "Move to card..." search box.
    MoveSearch(String),
    /// Up (-1) or Down (1) in the "Move to card..." picker.
    MoveStep(i32),
    /// The mouse is on this result of the picker.
    MoveHover(usize),
    /// Enter in the picker: move the message to the picked card.
    MoveChoose,
    Input(String),
    Send,
    /// Hold the typed message as a card until the agent is free.
    Hold,
    /// A held message: send it now, edit it, delete it; or send all (resume).
    Held(AgentId, u64, HeldAct),
    /// Up (`true`) or Down in the message box: an earlier message of the user.
    Recall(bool),
    /// Ctrl+V in the message box: attach an image, or paste text.
    PasteKey,
    /// An image read from the clipboard and saved in the background: the
    /// image, none (paste the text), or why it could not be added. It carries
    /// the draft of the chat Ctrl+V was pressed in, so it lands there (#518).
    ImagePasted(Option<DraftKey>, Result<Option<paste::PastedImage>, String>),
    /// The clipboard's text, for a normal paste.
    PasteText(Option<String>),
    /// Take an attached image out of the message box.
    RemoveImage(usize),
    /// Quote these words in the next message (the Quote button of a message).
    QuoteWords(String),
    /// Take the quote out of the message box.
    RemoveQuote,
    /// Ctrl+R in the message box: quote the agent's last reply in this chat;
    /// pressed again, the reply before it.
    QuoteReply,
    /// Open a sent image in the system's viewer.
    OpenImage(String),
    Stop(AgentId),
    /// An event from a turn: project, agent, turn number.
    Run(usize, AgentId, u64, RunEvent),
    /// A worker's folder as its turn started: project, agent, turn number.
    TurnBegan(usize, AgentId, u64, Option<changes::Start>),
    /// The files a worker's turn changed, for its chat: project, agent, the
    /// turn's thread.
    TurnChanged(usize, AgentId, model::Thread, Option<changes::Changes>),
    /// A worker's worktree was created (or not).
    Worktree(usize, u64, Result<(), String>),
    /// The ready tasks in one repo were checked against the same commit.
    BaseChecked(usize, usize, Vec<base::Base>),
    PollGithub,
    Prs(usize, usize, Result<Vec<PrInfo>, String>),
    Merge(u64),
    Review(review::Msg),
    /// A lead's `sub_issue` or `set_labels` is done: project key, lead.
    Tracker(u64, AgentId, Result<tracker::Done, String>),
    Merged(usize, Result<(), String>),
    DismissCard(u64),
    /// The card popup's Remove card asks first (`Some`), or the user keeps
    /// the card after all (`None`).
    AskRemove(Option<u64>),
    /// The folder of a card to remove was looked at: has it unpushed work?
    RemoveChecked(usize, u64, bool),
    /// The processes in a folder to remove are gone: check it and remove it.
    TidyReady(usize, u64, Box<Tidy>),
    /// A folder was dealt with, for the card with this title: `Some(reason)`
    /// when it was kept.
    FolderTidied(usize, u64, String, PathBuf, Option<String>),
    /// Bytes the worker build folders hold (counted in the background).
    BuildUsage(Option<u64>),
    /// The 'Free now' button.
    FreeBuild,
    /// Bytes freed by 'Free now', and why a folder was not cleaned.
    BuildFreed(u64, Option<String>, Vec<PathBuf>),
    /// The folder of a card whose pull request merged was looked at.
    MergedChecked(usize, u64, Box<Merged>),
    /// Cancel a task: the first click asks, the second one does it.
    CancelCard(u64),
    /// An agent called a tool of the MCP server.
    Mcp(mcp::Call),
    /// Turn outside access (#130) on or off.
    ToggleOutside,
    /// Make a new token for outside access; the old one stops working.
    NewOutsideToken,
    /// Resolve the secret only when clicked. Keep it out of widget state and Debug.
    CopyOutsideToken,
    /// One of the user's own tools called outside access.
    Outside(mcp::outside::Call),
}

/// Words quoted for the next message, with the chat they were quoted in.
pub struct Quoted {
    project: u64,
    agent: AgentId,
    thread: model::Thread,
    words: String,
    // Only a keyboard quote continues a cycle, in the same conversation.
    reply: Option<(u64, ui::chat::Filter)>,
}

/// Folders being cleaned, counted: two jobs (the normal cleanup and 'Free now')
/// may hold the same folder, and it is free only when the last one lets go.
#[derive(Default)]
pub struct InUse(std::collections::HashMap<PathBuf, usize>);

impl InUse {
    pub fn insert(&mut self, folder: PathBuf) {
        *self.0.entry(folder).or_insert(0) += 1;
    }
    pub fn remove(&mut self, folder: &PathBuf) {
        if let Some(n) = self.0.get_mut(folder) {
            *n -= 1;
            if *n == 0 {
                self.0.remove(folder);
            }
        }
    }
    pub fn contains(&self, folder: &PathBuf) -> bool {
        self.0.contains_key(folder)
    }
}

/// Repo path, worker folder, seed off, seed folder names.
type BuildJob = (PathBuf, PathBuf, bool, Vec<String>);

/// An ended card's build job, with who ran it.
struct Ended {
    job: BuildJob,
    worker: AgentId,
    card: u64,
}

type DraftKey = (u64, AgentId, model::Thread);

#[derive(Default)]
struct Draft {
    input: String,
    editor: iced::widget::text_editor::Content,
    images: Vec<paste::PastedImage>,
    quote: Option<Quoted>,
}

pub struct App {
    drafts: HashMap<DraftKey, Draft>,
    pub state: State,
    pub form: Option<Form>,
    pub selected: Option<AgentId>,
    pub input: String,
    /// The message box of the chat: several lines, with a cursor.
    pub editor: iced::widget::text_editor::Content,
    /// The selectable text of the messages, for the old chat view.
    pub texts: select::Texts,
    /// What the chat keeps between frames: where it is scrolled to, how tall
    /// its messages came out and their selectable words.
    pub chat_rows: ui::chat::View,
    /// The chat entry the user is choosing a card for ("Move to card...").
    pub moving: Option<ui::threads::Picker>,
    /// The thread the orchestrator chat shows.
    pub thread: model::Thread,
    /// The key of the project `thread` belongs to: card ids are per project.
    pub thread_project: u64,
    /// The Archived group of the thread list is open.
    pub archived_open: bool,
    /// The away digest of each project, by project key, until dismissed.
    pub digests: Vec<(u64, digest::Digest)>,
    /// The latest progress report of each project, by project key.
    pub reports: Vec<(u64, digest::Digest)>,
    /// When each project last had a report (or started counting), by key.
    report_at: Vec<(u64, u64)>,
    /// When `last_active` was last written to the saved state.
    active_saved: u64,
    /// The agent and time of a first Escape that waits for its second.
    escaped: Option<(AgentId, Instant)>,
    /// The list of keyboard shortcuts is open.
    help: bool,
    /// The command palette (Ctrl+K), and where Ctrl+J went last.
    pub palette: palette::Palette,
    /// Images pasted into the message box, sent with the next message.
    pub images: Vec<paste::PastedImage>,
    /// Pastes still being read and saved in the background.
    pub adding_images: usize,
    /// Words quoted for the next message, sent as `> ` lines before it.
    pub quote: Option<Quoted>,
    /// Where Up and Down are in the history of the chat, and which chat (#18).
    walk: Option<(DraftKey, history::Walk)>,
    /// Small pictures of the images sent in this run, by saved path.
    pub sent_thumbs: paste::Thumbs,
    /// Groups of steps in the chat that the user unfolded: the agent and
    /// the place of the group's first step.
    pub steps_open: std::collections::HashSet<(AgentId, usize)>,
    pub notice: Option<String>,
    /// The last column add or remove was refused (for the "Saved" mark).
    refused: bool,
    /// Why the app runs without a lock. Own slot, so other notices do not
    /// replace it; stays until the user dismisses it.
    pub lock_notice: Option<String>,
    pub focus: Option<usize>,
    pub settings: Option<Settings>,
    /// The command-line tools Sugento drives, and whether each is ready.
    pub tools: Vec<setup::Tool>,
    /// The real data, kept aside while the demo is on screen.
    saved: Option<State>,
    /// `owner/name` on GitHub of the repo of the open card, for its links.
    pub popup_github: Option<String>,
    /// What was said on the open card's pull request: (who, what).
    pub popup_talk: Vec<(String, String)>,
    popup: Option<(u64, Instant)>,
    /// The agent whose own popup is open, and since when.
    agent_popup: Option<(AgentId, Instant)>,
    ticks: u64,
    pulses: Vec<Pulse>,
    /// Runs `gh` for `add_repo`; tests give a fake one.
    gh: add_repo::Gh,
    push: add_repo::Push,
    /// News from the threads that talk to GitHub for `add_repo`.
    repo_events: (
        pace::Sender<add_repo::Event>,
        std::sync::mpsc::Receiver<add_repo::Event>,
    ),
    /// When the next slow tick must reach the app (#526).
    pace: std::sync::Arc<pace::Pace>,
    /// When the last tick reached the app.
    tick_at: Instant,
    /// GitHub repos Autopilot made without a click in this run.
    github_auto: u8,
    /// A private GitHub repo is being made right now.
    github_running: u8,
    births: Vec<Birth>,
    ghosts: Vec<Ghost>,
    /// Where the pointer was last seen.
    cursor: Option<iced::Point>,
    /// The middle mouse button is down: moving the mouse moves the board.
    panning: bool,
    grabbed: Option<Side>,
    ctrl: bool,
    /// The board zoom at which every board fits the window, as worked out
    /// the last time the boards were drawn.
    pub fit: std::cell::Cell<f32>,
    /// Whether boards are cut off at the left and at the right of the view,
    /// as worked out the last time the boards were drawn.
    pub edges: std::cell::Cell<(bool, bool)>,
    /// The window size the board last got its resting place for.
    window: Option<iced::Size>,
    /// The whole-window zoom at which `window` was measured. The window
    /// reports its size in zoomed pixels and says nothing when only the
    /// zoom changes.
    window_scale: f32,
    /// Board layout at the last resize, zoom, pane change or drag.
    pane_layout: layout::Panes,
    /// Side panes (left, right) the user opened from their rail.
    peek: [bool; 2],
    /// The window is minimised (or has no size): nothing on it moves, and
    /// the tick is slow (#358).
    pub hidden: bool,
    /// The unfocused window to check for minimisation. None while focused
    /// or after the platform reports that it cannot tell (Wayland).
    poll_window: Option<iced::window::Id>,
    /// The furthest the board view can scroll sideways, as worked out the
    /// last time it was drawn. iced pulls the real offset back when the
    /// content shrinks; this keeps our copy true.
    pub board_max_x: std::cell::Cell<f32>,
    /// The boards' top and bottom edge and the height of the view, in the
    /// pixels of the scrolled area, as of the last draw.
    pub board_rows: std::cell::Cell<(f32, f32, f32)>,
    /// A newer release, once one was found.
    pub update: Option<update::Release>,
    /// True while the update downloads.
    pub updating: bool,
    /// True while a look for a newer release is on its way.
    pub checking: bool,
    /// True once a look for a newer release came back.
    pub checked: bool,
    /// Why the last update did not work.
    pub update_error: Option<String>,
    /// The last look for a release by hand failed (not the install).
    pub check_failed: bool,
    /// When a look by hand came back: its result shows by the refresh
    /// button for a few seconds.
    pub check_result_at: Option<Instant>,
    /// How full each subscription is, as last read.
    pub usage: Vec<usage::ToolUsage>,
    /// When the last screen frame of a slide was drawn.
    last_frame: Instant,
    /// Per repo `(project, repo)`: the tick of the last `gh pr list` start,
    /// whether it is still running, and whether a poll was asked for while the
    /// gate was shut, so it runs as soon as the gate opens (#395). Behind a lock because `poll_repo`
    /// only borrows the app.
    poll_gate: std::sync::Mutex<HashMap<(usize, usize), (u64, bool, bool)>>,
    /// Per merged card `(project, card)`: the tick and the time of the last
    /// look at its folder, so a kept folder is not looked at on every answer
    /// from GitHub (#395).
    kept_looks: HashMap<(usize, u64), KeptLook>,
    /// The words typed into the model search.
    pub model_search: String,
    /// The card whose Cancel button was clicked once and waits for a yes.
    pub cancel_ask: Option<u64>,
    /// The card whose popup asks "Remove this card?".
    pub remove_ask: Option<u64>,
    /// Worker folders being checked for removal: no reopen meanwhile.
    pub tidying: InUse,
    /// At most one batch in flight per project and repo.
    base_checks: HashMap<(usize, usize), (PathBuf, Vec<base::Request>)>,
    /// Check a queued task's base before it starts. Off in most tests, which
    /// have no real repos.
    check_bases: bool,
    /// 'Free now' is running: a second press does nothing.
    pub freeing: bool,
    pub page: Page,
    /// The GitHub issues of each repo of the open project.
    pub issues: HashMap<usize, Vec<github::Issue>>,
    /// Saved issues, and what is being asked of GitHub right now.
    pub plan: plan_cache::Plan,
    /// What the user picked on the Plan tab.
    pub plan_view: plan_view::View,
    /// Done columns that show their older cards: project and column.
    older_open: std::collections::HashSet<(usize, u64)>,
    /// Done columns that show their archive: project and column.
    archive_open: std::collections::HashSet<(usize, u64)>,
    /// What is typed to find an archived card.
    pub archive_search: String,
    /// False when the open project's list of repos is folded away.
    pub tree_open: bool,
    /// How far that list is unfolded (0 to 1), while it slides.
    pub tree: f32,
    /// How far each column's cards are scrolled down.
    lane_at: HashMap<(Option<usize>, u64), f32>,
    /// How far open the left and right panes are (0 to 1), while they slide.
    panes: [f32; 2],
    /// How far each card's progress bar has grown (0 to 100); it eases to
    /// the card's percent when an agent changes it.
    bars: HashMap<(usize, u64), f32>,
    /// The step states each card showed last, to see which step was just
    /// ticked done.
    seen_steps: HashMap<u64, Vec<card_design::StepState>>,
    /// Steps just ticked done: how far their small pop has run (0 to 1).
    /// An entry is removed when it ends, so an idle board holds none.
    step_pops: HashMap<(u64, usize), f32>,
    /// Set when a step was set or changed (and once at the start); only
    /// then does a tick look at the cards' steps.
    /// `card_design::apply` is the only code that writes steps, and both
    /// places that call it set this.
    steps_dirty: bool,
    /// How many times the cards' steps were scanned (tests only).
    #[cfg(test)]
    step_scans: usize,
    /// Where the board area is scrolled to, kept so zooming does not scroll.
    board_at: iced::widget::scrollable::AbsoluteOffset,
    /// What the middle showed at the last tick; when it changes, the board
    /// view goes back to its resting place.
    view_key: Option<(Option<usize>, Option<usize>, bool, bool, bool, bool)>,
    /// The column every card was in at the last look, to notice moves.
    seen: HashMap<(usize, u64), (u64, Kind)>,
    /// Columns that are coming, going or moving.
    pub motion: board::Motion,
    /// Repo and title of every card on the boards, so a card that is taken
    /// away can still fade out where it was.
    faces: HashMap<(usize, u64), (usize, String, u64)>,
    watched: bool,
    /// What the status strip showed, so a chip pulses when it changes.
    strip: ui::strip::Watch,
    /// When a card last appeared or changed column.
    moved: HashMap<(usize, u64), Instant>,
    demo_step: u64,
    /// The turn each busy agent is running.
    turns: HashMap<(usize, AgentId), Turn>,
    /// The open Claude or Codex process of an agent, when live sessions are on.
    lives: HashMap<(usize, AgentId), session::Live>,
    /// Turns in a row, by agent, whose live session started without Sugento's
    /// tools.
    /// Agents that use one process per message after two such turns.
    live_off: std::collections::HashSet<(usize, AgentId)>,
    /// The log lines said when live sessions went off, one per agent.
    live_lines: Vec<String>,
    /// Processes of stopped turns that may not have ended yet.
    ending: Vec<((usize, AgentId), Tree)>,
    /// The app is closing: nothing new is started.
    closing: bool,
    reviews: review::Reviews,
    /// Number of the last turn started, so every turn has its own.
    last_turn: u64,
    /// Card folders that are missing, and when each was first missed.
    missing: HashMap<PathBuf, u64>,
    /// The folders are being looked at right now.
    looking: bool,
    /// What the scheduled check-ins remember.
    pub watch: heartbeat::Watch,
    /// `--demo`: sample data, nothing runs and nothing is saved.
    demo: bool,
    /// `--demo --born`: the columns still to be set up.
    born_later: Vec<model::BoardColumn>,
    /// The MCP server, when it is switched on (`SUGENTO_MCP=1`).
    mcp: Option<mcp::Server>,
    /// Outside access (#130), while it is on. Dropping it closes the port.
    outside: Option<mcp::outside::Running>,
    /// The last save did not reach the disk.
    save_failed: std::cell::Cell<bool>,
    /// The notice about failing saves was shown for this spell of failures.
    save_trouble_said: bool,
    /// Hashes of long files whose whole text is shown.
    mcp_shown: std::collections::HashSet<String>,
    /// Repo folders whose `.mcp.json` waits for the user's yes.
    mcp_asks: std::collections::BTreeMap<PathBuf, mcp::project::Ask>,
    claude_asks: std::collections::BTreeMap<PathBuf, claude_files::Ask>,
    /// Agents woken to use their tools, so that is not done twice in a row.
    nudged: std::collections::HashSet<(usize, AgentId)>,
    /// A worker's folder as its running turn started (turn number), to list
    /// what the turn changed when it ends (#97).
    turn_starts: HashMap<(usize, AgentId), (u64, changes::Start)>,
}

impl App {
    fn boot() -> (Self, Task<Message>) {
        perf::mark("boot starts");
        let booted = slow::timed("boot", String::new(), Self::boot_timed);
        perf::mark("boot ends");
        // iced sets up the GPU next.
        gpu::choose();
        booted
    }

    fn boot_timed() -> (Self, Task<Message>) {
        let demo = std::env::args().any(|arg| arg == "--demo");
        let mut state = if demo { demo::state() } else { store::load() };
        if demo && demo::big() {
            demo::make_big(&mut state);
        }
        perf::mark("boot: state ready");
        metrics::loaded(&mut state.projects);
        // Repos with no record yet are looked at off the UI thread, below.
        let mut unrecorded = if demo {
            Vec::new()
        } else {
            pin_repos(&mut state)
        };
        if state
            .current
            .is_some_and(|index| index >= state.projects.len())
        {
            state.current = None;
        }
        if !demo {
            for project in &mut state.projects {
                status::mark_finished(project);
                project.refresh_cards();
                question::adopt(project);
            }
        }
        for project in &mut state.projects {
            project.ensure_columns();
            project.keep_old_talk();
        }
        let lock_notice = lock::NOTICE.get().cloned();
        let pace = std::sync::Arc::new(pace::Pace::default());
        let mut app = Self {
            pane_layout: layout::panes(None, layout::Wants::from(&state), None),
            state,
            form: None,
            selected: None,
            drafts: HashMap::new(),
            input: String::new(),
            editor: iced::widget::text_editor::Content::new(),
            texts: Default::default(),
            chat_rows: Default::default(),
            moving: None,
            archived_open: false,
            thread: Default::default(),
            thread_project: 0,
            digests: Vec::new(),
            reports: Vec::new(),
            report_at: Vec::new(),
            active_saved: model::now(),
            escaped: None,
            help: false,
            palette: Default::default(),
            images: Vec::new(),
            quote: None,
            walk: None,
            adding_images: 0,
            sent_thumbs: Default::default(),
            steps_open: std::collections::HashSet::new(),
            notice: None,
            refused: false,
            lock_notice,
            focus: None,
            settings: None,
            tools: setup::tools(),
            saved: None,
            popup_github: None,
            popup_talk: Vec::new(),
            popup: None,
            agent_popup: None,
            ticks: 0,
            pulses: Vec::new(),
            gh: add_repo::real_gh(),
            push: add_repo::real_push(),
            repo_events: pace::channel(&pace),
            pace,
            tick_at: Instant::now(),
            github_auto: 0,
            github_running: 0,
            births: Vec::new(),
            ghosts: Vec::new(),
            motion: board::Motion::default(),
            cursor: None,
            panning: false,
            grabbed: None,
            ctrl: false,
            fit: std::cell::Cell::new(1.0),
            edges: std::cell::Cell::new((false, false)),
            window: None,
            window_scale: 1.0,
            peek: [false, false],
            hidden: false,
            poll_window: None,
            board_max_x: std::cell::Cell::new(f32::MAX),
            board_rows: std::cell::Cell::new((0.0, 0.0, 0.0)),
            usage: Vec::new(),
            update: None,
            updating: false,
            checking: false,
            checked: false,
            update_error: None,
            check_failed: false,
            check_result_at: None,
            last_frame: Instant::now(),
            poll_gate: Default::default(),
            kept_looks: HashMap::new(),
            model_search: String::new(),
            cancel_ask: None,
            remove_ask: None,
            tidying: Default::default(),
            base_checks: HashMap::new(),
            check_bases: true,
            freeing: false,
            page: Page::Board,
            issues: HashMap::new(),
            plan: plan_cache::Plan::default(),
            plan_view: plan_view::View::default(),
            older_open: std::collections::HashSet::new(),
            archive_open: std::collections::HashSet::new(),
            archive_search: String::new(),
            tree_open: true,
            tree: 1.0,
            lane_at: HashMap::new(),
            panes: [1.0, 1.0],
            bars: HashMap::new(),
            seen_steps: HashMap::new(),
            step_pops: HashMap::new(),
            steps_dirty: true,
            #[cfg(test)]
            step_scans: 0,
            board_at: iced::widget::scrollable::AbsoluteOffset::default(),
            view_key: None,
            seen: HashMap::new(),
            faces: HashMap::new(),
            watched: false,
            strip: Default::default(),
            moved: HashMap::new(),
            demo_step: 0,
            watch: heartbeat::Watch::default(),
            turns: HashMap::new(),
            lives: HashMap::new(),
            live_off: Default::default(),
            live_lines: Vec::new(),
            ending: Vec::new(),
            closing: false,
            reviews: Default::default(),
            last_turn: 0,
            missing: HashMap::new(),
            looking: false,
            demo,
            born_later: Vec::new(),
            mcp: None,
            outside: None,
            save_failed: Default::default(),
            save_trouble_said: false,
            mcp_asks: Default::default(),
            claude_asks: Default::default(),
            mcp_shown: Default::default(),
            nudged: Default::default(),
            turn_starts: HashMap::new(),
        };
        perf::mark("boot: app made");
        // Back after the app was closed for a while: say what changed.
        if !demo {
            app.note_presence();
        }
        // Before any turn starts: the private place for the repo's CLAUDE.md
        // text, cleared of what a crash left.
        if let Some(folder) = store::folder().filter(|_| !demo) {
            if let Err(error) = runner::use_notes_folder(folder.join("notes")) {
                eprintln!("sugento: no folder for the repo's CLAUDE.md text: {error}");
            }
            if let Err(error) = claude_files::use_folder(folder.join("plugins")) {
                eprintln!("sugento: no folder for the repo's Claude files: {error}");
            }
        }
        // Before any turn starts, so each one gets its tools.
        let serving = Task::batch([app.start_mcp(), app.start_outside()]);
        app.selected = app.project().and_then(Project::chief).map(|a| a.id);
        // The demo runs no checks; show what the line looks like.
        if demo {
            app.watch.write_line(0, "12:31");
        }
        // For screenshots of the demo: `--popup` opens a card (`--remove` with
        // its Remove card question), `--solo` one board,
        // `--plan` the Plan page.
        // `--retry` shows Retry on the orchestrator's last answer (#34).
        // `--edit` shows Edit on the user's last message (#18), in the same chat.
        if demo && std::env::args().any(|arg| arg == "--retry" || arg == "--edit") {
            demo::retried(&mut app.state.projects[0]);
        }
        // `--ask` opens the chat of a worker with an open question.
        if demo && std::env::args().any(|arg| arg == "--ask") {
            let asking = app.project().and_then(|p| {
                let mut all = p.agents.iter();
                all.find(|a| question::pending(a).is_some()).map(|a| a.id)
            });
            if let Some(id) = asking {
                app.selected = Some(id);
            }
        }
        // `--update` puts a status report in the orchestrator's chat.
        if demo
            && std::env::args().any(|arg| arg == "--update")
            && let Some(chief) = app.selected
            && let Some(project) = app.state.projects.first_mut()
            && let Some(agent) = project.agent_mut(chief)
        {
            demo::status_report(agent);
        }
        // `--report` shows the progress report in General.
        if demo
            && std::env::args().any(|arg| arg == "--report")
            && let Some(project) = app.state.projects.first_mut()
            && let Some(report) = digest::demo(project)
        {
            app.reports.push((project.key, report));
        }
        // `--ended` shows cards that a lead ended, one for each outcome, on the
        // board without the map and the side panes, so the done column fits.
        if demo && std::env::args().any(|arg| arg == "--ended") {
            (app.state.show_map, app.state.chat_open) = (false, false);
            app.state.sidebar_open = false;
        }
        if demo && std::env::args().any(|arg| arg == "--popup") {
            let card = app.project().and_then(|p| p.cards.get(4)).map(|c| c.id);
            if let Some(id) = card {
                let _ = app.update(Message::OpenCard(id));
                // `--remove` shows its Remove card question.
                if std::env::args().any(|arg| arg == "--remove") {
                    app.remove_ask = Some(id);
                }
            }
        }
        if demo && std::env::args().any(|arg| arg == "--plan") {
            app.page = Page::Plan;
        }
        if demo && std::env::args().any(|arg| arg == "--closed") {
            app.selected = demo::close_one(&mut app.state.projects[0]);
        }
        // `--archived` merges a card that has talk: its thread is archived,
        // and the Archived group of the thread list is open.
        if demo && std::env::args().any(|arg| arg == "--archived") {
            demo::archive_one(&mut app.state.projects[0]);
            app.archived_open = true;
        }
        // `--columns <n>` gives the demo n columns; `--born` starts it with
        // none and sets them up after a moment.
        if demo && let Some(count) = argument("--columns").and_then(|n| n.parse().ok()) {
            demo::columns(&mut app.state.projects[0], count);
        }
        // `--folded` collapses the second column.
        if demo
            && std::env::args().any(|arg| arg == "--folded")
            && let Some(column) = app.state.projects[0].columns.get_mut(1)
        {
            column.folded = Some(true);
        }
        if demo && std::env::args().any(|arg| arg == "--born") {
            app.born_later = std::mem::take(&mut app.state.projects[0].columns);
        }
        if demo && std::env::args().any(|arg| arg == "--solo") {
            app.focus = Some(0);
        }
        if demo
            && std::env::args().any(|arg| arg == "--live")
            && let Some(chief) = app.selected
            && let Some(project) = app.state.projects.first_mut()
            && let Some(agent) = project.agent_mut(chief)
        {
            demo::live_turn(agent);
        }
        // `--diff` opens a worker whose last turn changed files, with the
        // diff of its first file open (#97).
        if demo
            && std::env::args().any(|arg| arg == "--diff")
            && let Some(project) = app.state.projects.first_mut()
            && let Some(worker) = project.agents.iter_mut().find(|a| {
                matches!(a.role, Role::Worker { .. })
                    && !a.busy
                    && !a.needs_user
                    && a.error.is_empty()
            })
        {
            let entry = demo::changed_files(worker);
            let id = worker.id;
            app.selected = Some(id);
            let open = ui::chat::OpenDiff {
                loaded: Some(demo::diff()),
                all: false,
            };
            app.chat_rows.diffs.insert((id, entry, 0), open);
        }
        // `--code` shows a reply with Rust, JSON and shell code blocks.
        if demo
            && std::env::args().any(|arg| arg == "--code")
            && let Some(chief) = app.selected
            && let Some(project) = app.state.projects.first_mut()
            && let Some(agent) = project.agent_mut(chief)
        {
            demo::code_blocks(agent);
        }
        // `--text` shows a reply with lists, italics, a quote, a table and links.
        if demo
            && std::env::args().any(|arg| arg == "--text")
            && let Some(chief) = app.selected
            && let Some(project) = app.state.projects.first_mut()
            && let Some(agent) = project.agent_mut(chief)
        {
            demo::rich_text(agent);
        }
        if demo && std::env::args().any(|arg| arg == "--image") {
            app.images.push(paste::sample());
        }
        if demo && std::env::args().any(|arg| arg == "--nosidebar") {
            app.state.sidebar_open = false;
        }
        if demo && std::env::args().any(|arg| arg == "--nochat") {
            app.state.chat_open = false;
        }
        if demo && std::env::args().any(|arg| arg == "--nomap") {
            app.state.show_map = false;
        }
        if demo && std::env::args().any(|arg| arg == "--plan") {
            let _ = app.update(Message::ShowPage(Page::Plan));
            demo::plan_options(&mut app);
        }
        if demo && std::env::args().any(|arg| arg == "--manage") {
            if let Some(id) = app.selected {
                let _ = app.update(Message::OpenAgent(id));
            }
        }
        // `--lead` opens the popup of the first team lead.
        if demo && std::env::args().any(|arg| arg == "--lead") {
            let lead = app.project().and_then(|p| {
                let mut all = p.agents.iter();
                all.find(|a| matches!(a.role, Role::Lead { .. }))
                    .map(|a| a.id)
            });
            if let Some(id) = lead {
                let _ = app.update(Message::OpenAgent(id));
            }
        }
        // `--settings [page]` opens the settings, at a page by its name.
        if demo && std::env::args().any(|arg| arg == "--settings") {
            let _ = app.update(Message::OpenSettings);
            let wanted = argument("--settings").unwrap_or_default();
            if let Some(page) = ui::SETTINGS_PAGES
                .iter()
                .position(|p| p.name.eq_ignore_ascii_case(&wanted))
            {
                let _ = app.update(Message::SettingsPage(page));
            }
        }
        // `--jump` presses Ctrl+J once; `--palette <words>` opens the command
        // palette with the words typed in it.
        if demo && std::env::args().any(|arg| arg == "--jump") {
            let _ = app.update(Message::Shortcut(shortcuts::Shortcut::Next));
        }
        // `--empty` shows the first project with no tasks and no talk;
        // `--new` shows it as just made, without columns too.
        if demo && demo::still() {
            let new = std::env::args().any(|arg| arg == "--new");
            demo::empty(&mut app.state.projects[0], new);
        }
        // Start-up options for scripts:
        //   --new-project <repo folder>   make a project from one repo
        //   --say "<text>"                send a first message to the orchestrator
        let option = |name: &str| {
            let mut args = std::env::args().skip_while(move |arg| arg != name);
            args.nth(1)
        };
        let mut start = Task::none();
        // `--move-to [words]` opens "Move to card..." on the user's last
        // message in General, with the words typed in its search box.
        if demo && std::env::args().any(|arg| arg == "--move-to") {
            let last =
                app.project()
                    .and_then(|p| p.chief())
                    .and_then(|chief| {
                        chief.transcript.iter().rev().find(|e| {
                            e.who == model::Who::User && e.thread == model::Thread::General
                        })
                    })
                    .map(|e| e.id);
            if let Some(entry) = last {
                start = app.update(Message::MovePick(Some(entry)));
                let words = argument("--move-to").filter(|w| !w.starts_with("--"));
                let words = words.unwrap_or_default();
                let _ = app.update(Message::MoveSearch(words));
            }
        }
        // `--big --bench` runs the speed script (see `bench`).
        if demo && demo::big() && std::env::args().any(|arg| arg == "--bench") {
            start = Task::done(Message::Bench(0));
        }
        // With timing on, one message is sent at the first frame, to see how
        // soon the window answers it (#538).
        if perf::on() {
            let probe = Task::perform(perf::probe(), |()| Message::Bench(PROBE));
            start = Task::batch([start, probe]);
        }
        if demo && let Some(words) = argument("--palette") {
            start = app.update(Message::Shortcut(shortcuts::Shortcut::Palette));
            let _ = app.update(Message::Palette(palette::Msg::Query(words)));
        }
        // `--find <words>` opens the chat search with the words typed in it.
        if demo && let Some(words) = argument("--find") {
            let find = |find| Message::Chat(ui::chat::Event::Find(find));
            let open = app.update(Message::Shortcut(shortcuts::Shortcut::Find));
            let shown = app.update(find(ui::chat::Find::Query(words)));
            start = Task::batch([open, shown]);
        }
        // What was cut off when the app last closed comes first.
        let recovered = if demo {
            Task::none()
        } else {
            // Before any session is resumed, so none ever has two writers.
            end_leftovers(&app.state.projects);
            // Off the UI thread: a big temp folder must not delay the first frame.
            std::thread::spawn(|| keep::remove_old_folders(&std::env::temp_dir()));
            // Likewise the chat images nobody needs any more.
            if let Some(folder) = store::folder() {
                std::thread::spawn(move || {
                    paste::remove_old(
                        &folder.join("images"),
                        &folder.join("state.json"),
                        paste::KEEP,
                    );
                });
            }
            app.restart_cut_turns()
        };
        // `--paste` does what Ctrl+V does, once, with the real clipboard.
        if demo && std::env::args().any(|arg| arg == "--paste") {
            start = app.update(Message::PasteKey);
        }
        // `--setup <step>` opens the guided setup at a step, with an
        // optional `--repo <folder>` already filled in.
        if let Some(step) = option("--setup").and_then(|raw| raw.parse::<usize>().ok()) {
            let mut form = Form::default();
            if let Some(repo) = option("--repo") {
                form.name = PathBuf::from(&repo)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                form.checks = vec![setup::inspect(&repo)];
                form.repos = vec![repo];
            }
            form.step = step.min(3);
            app.form = Some(form);
        }
        if !demo {
            if let Some(repo) = option("--new-project") {
                let mut form = Form::default();
                form.name = PathBuf::from(&repo)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                form.repos = vec![repo];
                app.form = Some(form);
                let _ = app.create_project();
                // Its repos are looked at below like any unrecorded one.
                unrecorded.extend(
                    app.state
                        .projects
                        .iter()
                        .flat_map(|p| p.repos.iter())
                        .filter(|r| r.github.is_none())
                        .map(|r| r.path.clone()),
                );
            }
            if let Some(text) = option("--say") {
                app.input = text;
                start = app.send();
            }
        }
        let check = if demo {
            for tool in &mut app.tools {
                tool.state = setup::ToolState::Ready("ready".to_owned());
            }
            // `--missing` shows the setup's fixes: one tool not installed,
            // one signed out.
            if std::env::args().any(|arg| arg == "--missing") {
                for tool in &mut app.tools {
                    match tool.key {
                        "git" => tool.state = setup::ToolState::Missing,
                        "gh" => tool.state = setup::ToolState::SignedOut,
                        "codex" | "gemini" => tool.state = setup::ToolState::Missing,
                        _ => {}
                    }
                }
            }
            let meter = |label: &str, percent: f32, hours: u64| usage::Meter {
                label: label.to_owned(),
                percent,
                resets: Some(model::now() + hours * 3600 + 600),
            };
            app.usage = vec![
                usage::ToolUsage {
                    tool: "Claude",
                    plan: "max".to_owned(),
                    meters: vec![meter("5 hours", 62.0, 2), meter("Week", 34.0, 96)],
                    note: None,
                },
                usage::ToolUsage {
                    tool: "Codex",
                    plan: "plus".to_owned(),
                    meters: vec![meter("5 hours", 18.0, 4), meter("Week", 71.0, 50)],
                    note: None,
                },
            ];
            Task::none()
        } else {
            Task::perform(setup::check_all(), Message::ToolsChecked)
        };
        // Give the crash notice priority. The live sessions announcement
        // can wait until the next launch without losing its marker.
        if !demo && app.notice.is_none() {
            app.notice = last_run::NOTICE.get().cloned();
        }
        if !demo && app.state.live_flip_said && app.notice.is_none() {
            app.state.live_flip_said = false;
            app.notice = Some(LIVE_FLIP_NOTICE.to_owned());
            // The marker reaches the disk now, so this is said only once.
            app.save();
        }
        perf::mark("boot: chat words next");
        app.sync_texts();
        perf::mark("boot: chat words made");
        if !demo {
            app.kick_managed_seeds();
            app.clean_off_seeds();
        }
        let origins = origin_task(unrecorded);
        let half_made = if demo {
            Task::none()
        } else {
            recover_task(&app.state)
        };
        // iced runs the boot task as soon as the main window exists.
        let fit = window_size::fit(app.scale());
        (
            app,
            Task::batch([fit, serving, recovered, start, check, origins, half_made]),
        )
    }

    /// Zoom of the whole window. Set `SUGENTO_SCALE=0.8` to fit more on screen.
    fn scale(&self) -> f32 {
        std::env::var("SUGENTO_SCALE")
            .ok()
            .and_then(|raw| raw.parse::<f32>().ok())
            .unwrap_or(self.state.scale)
            .clamp(0.6, 1.6)
    }

    /// Starts the MCP server if it is switched on. Without it, agents use the
    /// action block only.
    fn start_mcp(&mut self) -> Task<Message> {
        let wanted = std::env::var_os("SUGENTO_MCP").is_some_and(|set| set == "1");
        let Some(folder) = store::folder().filter(|_| wanted && !self.demo) else {
            return Task::none();
        };
        match mcp::Server::bind(folder.join("mcp")) {
            Ok((mut server, listener)) => {
                // Tests never touch the real one; they set a fake home.
                let codex = std::env::var_os("CODEX_HOME").map(PathBuf::from);
                let codex = codex.or_else(|| Some(dirs::home_dir()?.join(".codex")));
                if let Some(home) = codex.filter(|_| !cfg!(test)) {
                    server.use_codex_home(home);
                }
                let serving = Task::run(server.serve(listener), Message::Mcp);
                self.mcp = Some(server);
                serving
            }
            Err(error) => {
                self.notice = Some(format!("The MCP server did not start: {error}"));
                Task::none()
            }
        }
    }

    fn theme(&self) -> Theme {
        style::theme()
    }

    fn subscription(&self) -> Subscription<Message> {
        let escape = iced::event::listen_with(|event, status, window| match event {
            // Tab walks the focus through the buttons and inputs. A text box
            // that took the key for itself is left alone.
            iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Tab),
                modifiers,
                ..
            }) if status == iced::event::Status::Ignored => Some(Message::Tab(modifiers.shift())),
            iced::Event::Window(iced::window::Event::Focused) => {
                Some(Message::WindowFocus(window, true))
            }
            iced::Event::Window(iced::window::Event::Unfocused) => {
                Some(Message::WindowFocus(window, false))
            }
            iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                // A held key must not count as two presses.
                repeat: false,
                ..
            }) => Some(Message::Escape),
            iced::Event::Mouse(
                event @ (iced::mouse::Event::CursorMoved { .. }
                | iced::mouse::Event::CursorLeft
                | iced::mouse::Event::ButtonPressed(iced::mouse::Button::Middle)
                | iced::mouse::Event::ButtonReleased(_)),
            ) => Some(Message::Mouse(event)),
            // Ctrl with + or - makes the whole app bigger or smaller.
            iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Character(key),
                modifiers,
                ..
            }) if modifiers.control() => match key.as_str() {
                "+" | "=" => Some(Message::Zoom(1)),
                "-" => Some(Message::Zoom(-1)),
                _ => None,
            },
            // A new window size: the board view goes back to its resting
            // place, so the boards stay where they belong.
            iced::Event::Window(
                iced::window::Event::Resized(size) | iced::window::Event::Opened { size, .. },
            ) => Some(Message::Resized(size)),
            iced::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(mods)) => {
                Some(Message::Ctrl(mods.control()))
            }
            iced::Event::Mouse(iced::mouse::Event::WheelScrolled { delta }) => {
                Some(Message::Wheel(match delta {
                    iced::mouse::ScrollDelta::Lines { y, .. } => y,
                    iced::mouse::ScrollDelta::Pixels { y, .. } => y / 40.0,
                }))
            }
            _ => None,
        });
        // While a popup slides in, redraw about 60 times a second so it
        // moves smoothly instead of in steps. Not on every screen frame: a
        // fast monitor gives 240 a second, and each one rebuilds and lays
        // out the whole board (#358). A flying card and a lit strip chip
        // ask for their own frames and need no rebuild (#366).
        let sliding = [self.popup.map(|p| p.1), self.agent_popup.map(|p| p.1)]
            .into_iter()
            .flatten()
            .any(|opened| opened.elapsed() < POPUP + Duration::from_millis(60));
        // A minimised window draws nothing, so it needs no frames either.
        let frames = if !self.hidden && (sliding || self.sliding()) {
            iced::time::every(GLIDE).map(|_| Message::Frame)
        } else {
            Subscription::none()
        };
        let palette = if self.palette.open {
            palette::keys()
        } else if self.moving.is_some() {
            ui::threads::keys()
        } else if self.chat_rows.search.open {
            ui::chat::search_keys()
        } else {
            Subscription::none()
        };
        // Real motion ticks at the full rate. Otherwise a beat once a second
        // reaches the app only when something the tick does is due: each
        // message rebuilds and draws the whole window (#526).
        let ticks = if self.beat_steps() == 1 {
            iced::time::every(TICK).map(|_| Message::Tick)
        } else {
            self.pace.set(self.tick_at + self.tick_wait());
            pace::beats(&self.pace, self.tick_interval())
        };
        Subscription::batch([
            ticks,
            iced::window::close_requests().map(|_| Message::Quit),
            escape,
            frames,
            palette,
        ])
    }

    fn view(&self) -> Element<'_, Message> {
        gpu::ready();
        perf::root(slow::timed("view", String::new(), || ui::view(self)))
    }

    /// Hands the data to the writer thread; the disk is never waited for here.
    fn save(&self) {
        if !self.demo {
            self.save_failed.set(!store::save(&self.state));
        }
    }

    /// Says so once when saving fails, and takes the notice back when a
    /// later write works (the writer keeps trying).
    fn note_save_trouble(&mut self, failing: bool) {
        if failing && !self.save_trouble_said {
            self.notice = Some(words::SAVE_FAILED.to_owned());
        } else if !failing && self.notice.as_deref() == Some(words::SAVE_FAILED) {
            self.notice = None;
        }
        self.save_trouble_said = failing;
        self.save_failed.set(failing);
    }

    /// Is Sugento's MCP server running?
    pub fn has_tools(&self) -> bool {
        self.mcp.is_some()
    }

    pub fn project(&self) -> Option<&Project> {
        self.state.projects.get(self.state.current?)
    }

    /// The travelling dot on a lead's line, if a message is on its way:
    /// its position from the orchestrator (0) to the lead (1), and whether
    /// it goes down.
    pub fn pulse(&self, lead: AgentId) -> Option<(f32, bool)> {
        let current = self.state.current?;
        let pulse = self
            .pulses
            .iter()
            .rev()
            .find(|p| p.project == current && p.lead == lead)?;
        let t = (pulse.at.elapsed().as_secs_f32() / PULSE.as_secs_f32()).min(1.0);
        Some((if pulse.down { t } else { 1.0 - t }, pulse.down))
    }

    /// The open card popup and how far its slide-in has come (0 to 1).
    pub fn popup(&self) -> Option<(u64, f32)> {
        let (card, opened) = self.popup?;
        let t = (opened.elapsed().as_secs_f32() / POPUP.as_secs_f32()).min(1.0);
        // Ease out: fast at first, then it settles.
        Some((card, 1.0 - (1.0 - t).powi(3)))
    }

    /// The agent whose popup is open, and how far the popup has slid in.
    pub fn agent_popup(&self) -> Option<(AgentId, f32)> {
        let (agent, opened) = self.agent_popup?;
        let t = (opened.elapsed().as_secs_f32() / POPUP.as_secs_f32()).min(1.0);
        Some((agent, 1.0 - (1.0 - t).powi(3)))
    }

    /// Is there typed work a shortcut would throw away: a started
    /// new-project form, or settings text not saved yet?
    fn unsaved(&self) -> bool {
        if self.form.as_ref().is_some_and(Form::has_input) {
            return true;
        }
        let (Some(settings), Some(project)) = (&self.settings, self.project()) else {
            return false;
        };
        settings.name.trim() != project.name
            || settings.brief.goal_dirty(project)
            || settings.brief.decisions_dirty()
            || settings.chief != project.chief_spec.label()
            || settings.repo_names.iter().any(|(path, typed)| {
                project
                    .repos
                    .iter()
                    .any(|r| &r.path == path && r.name != typed.trim())
            })
            || settings.column_names.iter().any(|(id, typed)| {
                project
                    .columns
                    .iter()
                    .any(|c| c.id == *id && c.name != typed.trim())
            })
    }

    /// Changes the project's models without opening the settings page.
    fn quick_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        let Some(project) = self.project() else {
            return;
        };
        let mut settings = Settings {
            name: project.name.clone(),
            chief: project.chief_spec.label(),
            workers: project
                .worker_specs
                .iter()
                .map(ModelSpec::label)
                .collect::<Vec<_>>()
                .join(", "),
            error: None,
            saved: None,
            repo_names: BTreeMap::new(),
            confirm_delete: false,
            column_names: BTreeMap::new(),
            seed_typed: BTreeMap::new(),
            confirm_reset: false,
            build_bytes: None,
            confirm_free: false,
            free_note: String::new(),
            page: 0,
            seed_consent: None,
            seed_info: Vec::new(),
            brief: BriefTyped::default(),
        };
        change(&mut settings);
        let open = self.settings.replace(settings);
        self.save_settings(Saved::Name);
        self.settings = open;
    }

    /// How many ticks pass between two looks at GitHub. While something
    /// is happening (an agent works, or a pull request is being checked)
    /// that is every 5 seconds, otherwise every 20. With many repos it
    /// slows down, so all repos together stay far below GitHub's limit of
    /// 5,000 questions an hour.
    fn poll_ticks(&self) -> u64 {
        let repos: usize = self.state.projects.iter().map(|p| p.repos.len()).sum();
        let lively = self.state.projects.iter().any(|project| {
            project.agents.iter().any(|agent| agent.busy)
                || project
                    .cards
                    .iter()
                    .any(|card| card.pr.is_some() && !card.merged)
        });
        let seconds = if lively { 5.0 } else { 20.0_f32 }.max(repos as f32 * 2.5);
        (seconds / TICK.as_secs_f32()).round() as u64
    }

    /// Where the board view rests. The plain board has no room around it.
    fn home(&self) -> iced::widget::scrollable::AbsoluteOffset {
        if self.state.show_map {
            home(0.0)
        } else {
            iced::widget::scrollable::AbsoluteOffset::default()
        }
    }

    /// Where the board's scroll view was last seen or sent.
    pub fn board_offset(&self) -> iced::widget::scrollable::AbsoluteOffset {
        self.board_at
    }

    /// How far the boards are scrolled sideways.
    pub fn board_x(&self) -> f32 {
        self.board_at.x.min(self.board_max_x.get()).max(0.0)
    }

    /// True while something on the screen moves: a spinner, a working card,
    /// a flying card or spark, a sliding pane, or the demo. Only real motion
    /// (`fast_motion`) makes the tick fast; the tests check both kinds.
    #[cfg(test)]
    fn animating(&self) -> bool {
        self.fast_motion() || self.ambient_motion()
    }

    /// How many ticks one timer beat counts, and so how fast the timer runs.
    fn beat_steps(&self) -> u64 {
        beat_steps(self.fast_motion(), self.hidden)
    }

    /// Should the visible widgets animate and ask for their own frames?
    pub fn live(&self) -> bool {
        !self.hidden && !self.state.reduce_motion
    }

    fn clear_flights(&mut self) {
        self.pulses.clear();
        self.births.clear();
        self.ghosts.clear();
        self.moved.clear();
    }

    /// Discard transient effects when hidden. On return take the current
    /// board as the starting point, including changes since the last tick.
    fn set_hidden(&mut self, hidden: bool) {
        if self.hidden == hidden {
            return;
        }
        self.clear_flights();
        self.step_pops.clear();
        self.bars.clear();
        if hidden {
            self.motion = Default::default();
        } else {
            self.watch_cards();
        }
        self.hidden = hidden;
    }

    /// The time between two ticks now.
    pub fn tick_interval(&self) -> Duration {
        TICK * self.beat_steps() as u32
    }

    /// Whole beats since the last tick, at least one. The timer skips the
    /// beats nothing needed; the tick still counts their time, so every
    /// timer that counts ticks keeps its length in seconds.
    fn beats_since_tick(&self) -> u64 {
        let beats = self.tick_at.elapsed().as_secs_f64() / SLOW_TICK.as_secs_f64();
        (beats.round() as u64).max(1)
    }

    /// How long after the last tick the next slow tick is needed (#526).
    /// Each tick rebuilds and draws the whole window, so it comes only as
    /// often as what it does needs.
    pub fn tick_wait(&self) -> Duration {
        let mut wait = if self.hidden {
            CALM_WAIT
        } else {
            self.labels_wait(model::now())
        };
        if !self.hidden
            && let Some(end) = self
                .state
                .current
                .and_then(|place| self.strip.glow_ends(place))
        {
            // With Reduce motion a lit row stays lit until a tick after this.
            wait = wait.min(end.saturating_duration_since(self.tick_at));
        }
        if self.needs_second() {
            wait = SLOW_TICK;
        }
        if !self.demo {
            // Work in the background: retries after a limit, the watchdog,
            // the queue, news from GitHub. A few seconds late is fine, and
            // a look at GitHub comes when it is due.
            let poll = TICK * steps_to(self.ticks, self.poll_ticks(), 0) as u32;
            wait = wait.min(DUTY_WAIT).min(poll);
        }
        wait.max(SLOW_TICK)
    }

    /// Something needs the tick every second: a change since the last tick
    /// (a moved card flies, the strip and the board's place follow on the
    /// tick), the first seconds (the demo's timeline), a note that goes
    /// after a few seconds, a page that reads on the tick, or work that
    /// cannot wait.
    fn needs_second(&self) -> bool {
        self.strip.pending()
            || self.ticks <= BORN_TICK.max(END_AT)
            || self.check_result_at.is_some()
            || self.palette.open
            || self.settings.is_some()
            || (!cfg!(windows) && self.poll_window.is_some())
            || (!self.demo && (self.poll_held() || self.lead_waits()))
    }

    /// A look at GitHub was asked for while its gate was shut.
    fn poll_held(&self) -> bool {
        let gate = self.poll_gate.lock().unwrap_or_else(|e| e.into_inner());
        // A repo that is gone never runs its look, so it must not hold the
        // tick at a second for good.
        gate.iter().any(|(&(pi, repo), entry)| {
            entry.2
                && self
                    .state
                    .projects
                    .get(pi)
                    .is_some_and(|project| repo < project.repos.len())
        })
    }

    /// A busy lead has mail, so the watchdog may cut its turn
    /// (`cut_waiting_leads`).
    fn lead_waits(&self) -> bool {
        self.lives.keys().any(|&(pi, id)| {
            self.turns.contains_key(&(pi, id))
                && self
                    .state
                    .projects
                    .get(pi)
                    .and_then(|project| project.agent(id))
                    .is_some_and(|agent| agent.busy && !agent.inbox.is_empty())
        })
    }

    /// How soon a time on the open project's screen changes by itself.
    /// Under a minute it counts seconds ("12s ago" on a live line, #446),
    /// so every second; after that it shows minutes, so every 10 seconds
    /// within the hour and every minute after.
    fn labels_wait(&self, now: u64) -> Duration {
        let Some(project) = self.project() else {
            return CALM_WAIT;
        };
        let age = |at: u64| (at > 0).then(|| now.saturating_sub(at));
        // The youngest time shown in seconds under a minute ("12s ago").
        let mut seconds = u64::MAX;
        // The youngest time shown in minutes, or "just now" before that.
        let mut minutes = u64::MAX;
        // Seconds until a time changes by itself between two of those
        // steps: "just now" becomes "1m", a live card turns "Quiet".
        let mut soon = u64::MAX;
        for agent in &project.agents {
            if !agent.busy || agent.stopped_by_user {
                continue;
            }
            let last = agent.transcript.last().map_or(0, |entry| entry.at);
            for shown in [agent.activity_at, last].into_iter().filter_map(age) {
                seconds = seconds.min(shown);
            }
            if let Some(silent) = age(agent.heard)
                && silent < card_design::QUIET_AFTER
            {
                soon = soon.min(card_design::QUIET_AFTER - silent);
            }
        }
        for card in &project.cards {
            if card.metrics.measured() && card.metrics.phase != metrics::Phase::Stopped {
                seconds = seconds.min(card.metrics.at(now).total_time());
            }
            if let Some(updated) = age(card.updated) {
                minutes = minutes.min(updated);
                if updated < 60 {
                    soon = soon.min(60 - updated);
                }
            }
        }
        let wait = if seconds < 60 {
            SLOW_TICK
        } else if seconds.min(minutes) < 3600 || self.page == Page::Plan {
            MINUTE_WAIT
        } else {
            CALM_WAIT
        };
        match soon {
            u64::MAX => wait,
            secs => wait.min(Duration::from_secs(secs)),
        }
    }

    /// True while something moves that needs full frame rate: flying cards
    /// and sparks, sliding panes, bars, step ticks, or the demo.
    fn fast_motion(&self) -> bool {
        (self.demo && !demo::big())
            || self.ticks < 3
            || self.sliding()
            || !self.pulses.is_empty()
            || !self.births.is_empty()
            || !self.ghosts.is_empty()
            || !self.moved.is_empty()
            || self.motion.moving()
            || self.card_motion()
    }

    /// True while only slow, never-ending motion runs: a spinner or a
    /// working card's pulse. It asks for its own ten frames a second (see
    /// `ambient`), so it needs no fast tick.
    #[cfg(test)]
    fn ambient_motion(&self) -> bool {
        self.checking
            || self.check_result_at.is_some()
            || self
                .tools
                .iter()
                .any(|t| t.state == setup::ToolState::Checking)
            || self.state.projects.iter().any(|project| {
                project.agents.iter().any(|agent| agent.busy)
                    || project.cards.iter().any(|card| {
                        card.review.running || matches!(card.kind, Kind::Working | Kind::InReview)
                    })
            })
    }

    /// True while a side pane or the repo list is still sliding.
    fn sliding(&self) -> bool {
        let goals = [
            (self.panes[0], self.state.sidebar_open),
            (self.panes[1], self.state.chat_open),
            (self.tree, self.tree_open),
        ];
        goals
            .into_iter()
            .any(|(now, open)| (now - if open { 1.0 } else { 0.0 }).abs() > 0.001)
    }

    /// Moves the side panes and the repo list towards open or shut by
    /// `seconds` of time. A full slide takes about a fifth of a second.
    fn slide(&mut self, seconds: f32) {
        // While frames drive the slide, the slower tick stays out of it.
        let step = seconds / 0.2;
        let goal = if self.tree_open { 1.0 } else { 0.0 };
        self.tree += (goal - self.tree).clamp(-step, step);
        for (pane, open) in [self.state.sidebar_open, self.state.chat_open]
            .into_iter()
            .enumerate()
        {
            let goal = if open { 1.0 } else { 0.0 };
            self.panes[pane] += (goal - self.panes[pane]).clamp(-step, step);
        }
    }

    /// The length the bar of a card shows now, in percent.
    pub fn bar(&self, card: &Card) -> f32 {
        // Only explicit percentages animate. Read steps for the open popup,
        // without scanning every card's plan on each frame.
        match card.design.progress {
            Some(goal) => self
                .state
                .current
                .and_then(|pi| self.bars.get(&(pi, card.id)))
                .copied()
                .unwrap_or(f32::from(goal)),
            None => f32::from(card_design::percent(&card.design).unwrap_or(0)),
        }
    }

    /// How far the pop of a step just ticked done has run: 0 at the start,
    /// 1 when it is over or there is none.
    pub fn step_pop(&self, card: u64, index: usize) -> f32 {
        self.step_pops.get(&(card, index)).copied().unwrap_or(1.0)
    }

    /// True while any card part is still animating (bars or step ticks).
    pub fn card_motion(&self) -> bool {
        !self.step_pops.is_empty()
            || self
                .progress_goals()
                .any(|(id, goal)| self.bars.get(&id).is_some_and(|b| *b != goal))
    }

    // Card numbers start over in each project. Sharing one bar between two
    // different goals would keep the fast tick running forever.
    fn progress_goals(&self) -> impl Iterator<Item = ((usize, u64), f32)> {
        self.state.projects.iter().enumerate().flat_map(|(pi, p)| {
            p.cards
                .iter()
                .filter_map(move |c| Some(((pi, c.id), f32::from(c.design.progress?))))
        })
    }

    /// Starts a pop for each step that turned done since the last look, and
    /// moves the running ones on; a pop ends by itself in about 0.3 s. A
    /// card seen for the first time pops nothing.
    fn tick_steps(&mut self) {
        if self.steps_dirty {
            self.steps_dirty = false;
            self.scan_steps();
        }
        self.step_pops.retain(|(id, index), at| {
            *at += 0.12;
            *at < 1.0 && self.seen_steps.get(id).is_some_and(|s| *index < s.len())
        });
    }

    /// Looks at every card's steps once, after a change.
    fn scan_steps(&mut self) {
        #[cfg(test)]
        {
            self.step_scans += 1;
        }
        let mut now = HashMap::new();
        for card in self.state.projects.iter().flat_map(|p| &p.cards) {
            if card.design.steps.is_empty() {
                continue;
            }
            let states: Vec<_> = card.design.steps.iter().map(|s| s.state).collect();
            if let Some(before) = self.seen_steps.get(&card.id) {
                for (index, state) in states.iter().enumerate() {
                    let was = before.get(index).copied();
                    if *state == card_design::StepState::Done
                        && was.is_some_and(|w| w != card_design::StepState::Done)
                    {
                        self.step_pops.insert((card.id, index), 0.0);
                    }
                }
            }
            now.insert(card.id, states);
        }
        self.seen_steps = now;
    }

    /// Eases every bar towards its card's percent; a bar that is not shown
    /// is forgotten, so it starts again at the real value.
    fn grow_bars(&mut self) {
        let goals: HashMap<_, _> = self.progress_goals().collect();
        self.bars.retain(|id, _| goals.contains_key(id));
        for (id, goal) in goals {
            let now = self.bars.entry(id).or_insert(goal);
            *now += (goal - *now) * 0.25;
            if (goal - *now).abs() < 0.5 {
                *now = goal;
            }
        }
    }

    /// How lit a card is: 1 right after it appeared or changed column, then
    /// down to 0.
    pub fn glow(&self, card: u64) -> f32 {
        let Some(current) = self.state.current else {
            return 0.0;
        };
        self.moved
            .get(&(current, card))
            .map(|at| (1.0 - at.elapsed().as_secs_f32() / GLOW.as_secs_f32()).max(0.0))
            .unwrap_or(0.0)
    }

    /// How far a new card has come onto the board (0 to 1). A card stays
    /// hidden until its spark has landed.
    pub fn reveal(&self, card: u64) -> f32 {
        let current = self.state.current;
        self.births
            .iter()
            .find(|b| Some(b.project) == current && b.card == card)
            .map(|b| ((b.at.elapsed().as_secs_f32() - LAND) / 0.5).clamp(0.0, 1.0))
            .unwrap_or(1.0)
    }

    /// The running "worker is born" effects of one lead, each from 0 to 1.
    pub fn births(&self, lead: AgentId) -> Vec<f32> {
        let current = self.state.current;
        self.births
            .iter()
            .filter(|b| Some(b.project) == current && b.lead == lead)
            .map(|b| (b.at.elapsed().as_secs_f32() / BIRTH.as_secs_f32()).min(1.0))
            .collect()
    }

    /// How far the cards of a column are scrolled down.
    pub fn lane_offset(&self, repo: Option<usize>, column: u64) -> f32 {
        self.lane_at.get(&(repo, column)).copied().unwrap_or(0.0)
    }

    /// The window width in the pixels the screen is laid out in, once the
    /// window said its size. The size it said was in the zoom of that
    /// moment; a zoom since then makes the same window more or fewer pixels.
    fn window_width(&self) -> Option<f32> {
        self.window
            .map(|size| size.width * self.window_scale / self.scale())
    }

    fn layout_panes(&mut self) {
        self.pane_layout = layout::panes(
            self.window_width(),
            self.pane_wants(),
            Some(self.pane_layout),
        );
    }

    /// The width after both panes finish sliding. Opening chat can also
    /// shrink or fold the project list.
    pub fn board_width(&self) -> Option<f32> {
        Some(layout::board_room(
            self.window_width()?,
            self.pane_wants(),
            self.panes(),
        ))
    }

    /// How the side panes show in this window: open, or folded to a rail.
    /// Off the board (settings, a form, the welcome page) the project list
    /// is always whole.
    pub fn panes(&self) -> layout::Panes {
        let on_board = self.form.is_none() && self.settings.is_none() && self.project().is_some();
        let mut panes = self.pane_layout;
        if !on_board {
            panes.sidebar_most = layout::SIDEBAR_MAX;
            panes.sidebar = layout::Pane::Open(
                self.state
                    .sidebar
                    .clamp(layout::SIDEBAR_MIN, layout::SIDEBAR_MAX),
            );
        }
        panes
    }

    /// The pane widths and states the user chose.
    fn pane_wants(&self) -> layout::Wants {
        layout::Wants {
            peek: self.peek,
            ..layout::Wants::from(&self.state)
        }
    }

    fn is_rail(&self, side: Side) -> bool {
        match side {
            Side::Left => self.pane_layout.sidebar == layout::Pane::Rail,
            Side::Right => self.pane_layout.chat == layout::Pane::Rail,
        }
    }

    fn reveal_rail(&mut self, side: Side) {
        if self.is_rail(side) {
            // Two forced-open panes can consume the entire window.
            self.peek = [side == Side::Left, side == Side::Right];
            self.layout_panes();
        }
    }

    /// Opening a conversation must reveal the composer, even when the
    /// chat was already enabled but reduced to a rail.
    fn show_chat(&mut self) {
        if !self.state.chat_open {
            self.state.chat_open = true;
            self.layout_panes();
        }
        self.reveal_rail(Side::Right);
    }

    /// The width a side pane is drawn at when whole.
    pub fn pane_width(&self, side: Side) -> f32 {
        let panes = self.panes();
        let (pane, least) = match side {
            Side::Left => (panes.sidebar, layout::SIDEBAR_MIN),
            Side::Right => (panes.chat, layout::CHAT_MIN),
        };
        match pane {
            layout::Pane::Open(width) => width,
            layout::Pane::Rail => least,
        }
    }

    /// How far open a side pane is, from 0 (hidden) to 1, eased.
    pub fn pane(&self, side: Side) -> f32 {
        let t = self.panes[if side == Side::Left { 0 } else { 1 }];
        t * t * (3.0 - 2.0 * t)
    }

    /// How far a card has slid into the column it just moved to (0 to 1).
    pub fn arrive(&self, card: u64) -> f32 {
        let Some(current) = self.state.current else {
            return 1.0;
        };
        self.moved
            .get(&(current, card))
            .map(|at| ((at.elapsed().as_secs_f32() - SHRINK - HOP) / ARRIVE).clamp(0.0, 1.0))
            .unwrap_or(1.0)
    }

    /// Cards that just left this column of this repo: id, the time that
    /// decides its place, title, seconds since it left, and whether it is
    /// on its way to another column.
    pub fn ghosts(&self, repo: usize, column: u64) -> Vec<(u64, u64, String, f32, Left)> {
        let current = self.state.current;
        self.ghosts
            .iter()
            .filter(|g| Some(g.project) == current && g.repo == repo && g.column == column)
            .map(|g| {
                (
                    g.card,
                    g.updated,
                    g.title.clone(),
                    g.at.elapsed().as_secs_f32(),
                    g.how,
                )
            })
            .collect()
    }

    /// The title of a card on its way to another column, cut by `fit` to
    /// `room` pixels. Cut once per flight and width, then reused, so a frame
    /// of the flight measures no text (#471).
    pub fn fly_title(
        &self,
        card: u64,
        room: f32,
        fit: impl FnOnce(&str, f32) -> String,
    ) -> Option<std::sync::Arc<str>> {
        let current = self.state.current;
        let ghost = self
            .ghosts
            .iter()
            .rev()
            .find(|g| Some(g.project) == current && g.card == card)?;
        let room = room.round();
        let mut fitted = ghost.fitted.borrow_mut();
        if let Some((_, title)) = fitted.iter().find(|(width, _)| *width == room) {
            return Some(title.clone());
        }
        let title: std::sync::Arc<str> = fit(&ghost.title, room).into();
        // A few widths at most: the old lane and the flight.
        if fitted.len() >= 4 {
            fitted.remove(0);
        }
        fitted.push((room, title.clone()));
        Some(title)
    }

    /// How brightly a lead's board is lit by a worker landing on it (1 down
    /// to 0).
    pub fn landing(&self, lead: AgentId) -> f32 {
        let current = self.state.current;
        self.births
            .iter()
            .filter(|b| Some(b.project) == current && b.lead == lead)
            .map(|b| {
                let t = b.at.elapsed().as_secs_f32();
                if t < LAND - 0.25 {
                    0.0
                } else if t < LAND {
                    (t - (LAND - 0.25)) / 0.25
                } else {
                    (1.0 - (t - LAND) / 0.9).max(0.0)
                }
            })
            .fold(0.0, f32::max)
    }

    /// New workers on their way to the board: the repo each belongs to and
    /// the flight of its spark. The canvas reads the clock when it draws.
    pub fn dives(&self) -> Vec<(usize, map::Flight)> {
        let Some(project) = self.project() else {
            return Vec::new();
        };
        let current = self.state.current;
        self.births
            .iter()
            .filter(|b| Some(b.project) == current)
            .filter_map(|b| {
                let repo = project.cards.iter().find(|c| c.id == b.card)?.repo;
                // Flies from DIVE to LAND, then the card opens for 0.5 s.
                let flight = map::Flight {
                    start: b.at + Duration::from_secs_f32(DIVE),
                    fly: LAND - DIVE,
                    open: 0.5,
                };
                Some((repo, flight))
            })
            .collect()
    }

    /// Does this done column of the open project show its older cards?
    pub fn older_shown(&self, column: u64) -> bool {
        let current = self.state.current;
        current.is_some_and(|project| self.older_open.contains(&(project, column)))
    }

    /// Does this done column of the open project show its archive?
    pub fn archive_shown(&self, column: u64) -> bool {
        let current = self.state.current;
        current.is_some_and(|project| self.archive_open.contains(&(project, column)))
    }

    /// Cards on their way to another column: repo, from, to, the card, the
    /// flight of its spark, and how it left. The canvas reads the clock when
    /// it draws, so the spark moves without a rebuild.
    pub fn hops(&self) -> Vec<(usize, u64, u64, u64, map::Flight, Left)> {
        let current = self.state.current;
        self.ghosts
            .iter()
            .filter(|g| Some(g.project) == current)
            .filter_map(|g| {
                // A merged card celebrates in its place instead of flying,
                // and an ended one flies once it showed its outcome.
                let t = g.at.elapsed().as_secs_f32() - g.how.hold();
                if matches!(g.how, Left::Shipped | Left::Removed) || t < 0.0 {
                    return None;
                }
                // It flies once the card shrank, then the card opens.
                let flight = map::Flight {
                    start: g.at + Duration::from_secs_f32(g.how.hold() + SHRINK),
                    fly: HOP,
                    open: ARRIVE,
                };
                Some((g.repo, g.column, g.to?, g.card, flight, g.how))
            })
            .collect()
    }

    /// Cards that were just merged or ended with success: repo, the column
    /// they were in, the card, when the celebration started and how many
    /// seconds after that it stops.
    pub fn cheers(&self) -> Vec<(usize, u64, u64, Instant, f32)> {
        let current = self.state.current;
        self.ghosts
            .iter()
            .filter(|g| Some(g.project) == current)
            .filter_map(|g| {
                let end = match g.how {
                    Left::Shipped => map::CHEER,
                    // The same celebration, up to where its spark would
                    // leave: here the card itself travels on.
                    Left::Ended(Outcome::Success)
                        if g.at.elapsed().as_secs_f32() < g.how.hold() =>
                    {
                        g.how.hold()
                    }
                    _ => return None,
                };
                Some((g.repo, g.column, g.card, g.at, end))
            })
            .collect()
    }

    /// How brightly a column's title is lit because a card just arrived
    /// there (1 down to 0).
    pub fn lane_flash(&self, repo: usize, column: u64) -> f32 {
        let current = self.state.current;
        self.ghosts
            .iter()
            .filter(|g| Some(g.project) == current && g.repo == repo && g.to == Some(column))
            .map(|g| (g, g.at.elapsed().as_secs_f32() - g.how.hold()))
            .filter(|&(_, t)| t >= 0.0)
            .map(|(_, t)| 1.0 - (t / GHOST.as_secs_f32()).min(1.0))
            .fold(0.0, f32::max)
    }

    /// Notices cards and columns that are new or changed place, so they can
    /// move there and light up.
    fn watch_cards(&mut self) {
        let still = !self.live();
        let now = Instant::now();
        let mut live = std::collections::HashSet::new();
        for (pi, project) in self.state.projects.iter().enumerate() {
            let shown = project.columns.iter().filter(|c| project.shows(c));
            self.motion.watch(pi, shown, still, now);
            for card in &project.cards {
                let key = (pi, card.id);
                live.insert(key);
                let column = project.column_for(card).map_or(0, |c| c.id);
                let before = self.seen.insert(key, (column, card.kind));
                // How the card left its old place, if it did.
                let how = match &card.marks.ended {
                    _ if before.is_some_and(|before| before.1 == Kind::Shipped) => Left::Moved,
                    Some(ended) => Left::Ended(ended.outcome),
                    None if card.kind == Kind::Shipped => Left::Shipped,
                    None => Left::Moved,
                };
                if self.watched && !still && before.map(|before| before.0) != Some(column) {
                    // An ended card lights up when it gets there.
                    let wait = Duration::from_secs_f32(how.hold());
                    self.moved.insert(key, now + wait);
                }
                if self.watched
                    && !still
                    && let Some((old, _)) = before
                    && old != column
                    && old != 0
                {
                    // A second move supersedes the first flight, including
                    // its reserved slot and cached title. Other cards keep flying.
                    self.ghosts.retain(|g| (g.project, g.card) != key);
                    // The card folds up in its old place and flies to its new one.
                    let updated = self.faces.get(&key).map_or(card.updated, |face| face.2);
                    self.ghosts.push(Ghost {
                        project: pi,
                        repo: card.repo,
                        column: old,
                        to: Some(column),
                        how,
                        card: card.id,
                        updated,
                        title: card_title(card),
                        at: now,
                        fitted: Default::default(),
                    });
                }
                self.faces
                    .insert(key, (card.repo, card_title(card), card.updated));
            }
        }
        self.watched = true;
        // Cards that are gone (merged, removed) shrink away instead of
        // vanishing.
        let gone: Vec<(usize, u64)> = self
            .seen
            .keys()
            .filter(|key| !live.contains(key))
            .copied()
            .collect();
        for key in gone {
            self.ghosts.retain(|g| (g.project, g.card) != key);
            let column = self.seen.remove(&key);
            let face = self.faces.remove(&key);
            if !still && let (Some((column, _)), Some((repo, title, updated))) = (column, face) {
                self.ghosts.push(Ghost {
                    project: key.0,
                    repo,
                    column,
                    to: None,
                    how: Left::Removed,
                    card: key.1,
                    updated,
                    title,
                    at: now,
                    fitted: Default::default(),
                });
            }
        }
        self.ghosts
            .retain(|g| g.at.elapsed().as_secs_f32() < GHOST.as_secs_f32() + g.how.hold());
        self.moved.retain(|_, at| at.elapsed() < GLOW);
    }

    /// Keeps the demo alive, like a big team at work: several times a
    /// second a worker is born, a task opens its pull request, checks turn
    /// green or red, a fix starts, or a task is merged.
    fn demo_tick(&mut self) {
        const DOING: [&str; 10] = [
            "Editing checkout.tsx",
            "Running npm test",
            "Reading the API client",
            "Writing a migration",
            "Fixing a type error",
            "Pushing the branch",
            "Searching the code",
            "Writing tests",
            "Running the linter",
            "Reading the issue",
        ];
        const VERBS: [&str; 10] = [
            "Add",
            "Fix",
            "Speed up",
            "Refactor",
            "Test",
            "Redesign",
            "Cache",
            "Validate",
            "Translate",
            "Log",
        ];
        const THINGS: [&str; 12] = [
            "gift card balance",
            "checkout totals",
            "the redeem endpoint",
            "expiry reminders",
            "the receipt email",
            "refund to gift card",
            "QR code scanner",
            "the orders list",
            "push notifications",
            "the sign-in screen",
            "currency rounding",
            "the admin report",
        ];
        /// About this many tasks are on the boards at once.
        const CROWD: usize = 42;
        let live = self.live();
        let Some(project) = self.state.projects.get_mut(0) else {
            return;
        };
        // A simple dice: the same demo every time, but it looks random.
        let mut seed = self.ticks.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5DEE_CE66D;
        let mut roll = |sides: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 8) as usize % sides.max(1)
        };
        // What the workers say they are doing keeps changing.
        if self.ticks.is_multiple_of(12) {
            let working: Vec<&mut Card> = project
                .cards
                .iter_mut()
                .filter(|c| c.kind == Kind::Working)
                .collect();
            let many = working.len();
            for (index, card) in working.into_iter().enumerate() {
                if roll(many.max(3)) < 3 || index == roll(many) {
                    card.label = DOING[roll(DOING.len())].to_owned();
                }
            }
            // Checks tick up on pull requests that are being checked.
            for card in project
                .cards
                .iter_mut()
                .filter(|c| c.kind == Kind::InReview)
            {
                if let Some(pr) = &mut card.pr
                    && pr.checks_passed < pr.checks_total
                    && card.label.ends_with("passed")
                {
                    pr.checks_passed = (pr.checks_passed + 1 + roll(4) as u32).min(pr.checks_total);
                    card.label = format!("{}/{} passed", pr.checks_passed, pr.checks_total);
                }
            }
        }
        // Messages travel between the orchestrator and the leads.
        if self.ticks.is_multiple_of(20) {
            let repo = roll(project.repos.len());
            if live && let Some(lead) = project.lead_of(repo) {
                self.pulses.push(Pulse {
                    project: 0,
                    lead: lead.id,
                    down: roll(2) == 0,
                    at: Instant::now(),
                });
            }
        }
        if !self.ticks.is_multiple_of(9) {
            return;
        }
        self.demo_step += 1;
        // Merged tasks leave the board a moment after their celebration.
        let now = model::now();
        project
            .cards
            .retain(|c| !c.merged || c.closed || now < c.updated + 3);
        let count = |cards: &[Card], column: Kind| {
            cards
                .iter()
                .filter(|c| c.kind == column && !c.merged && !c.needs_user)
                .count()
        };
        let active = project.cards.iter().filter(|c| !c.merged).count();
        let ready = count(&project.cards, Kind::Ready);
        // Pick what happens now. A full board merges more, an empty one
        // starts more workers.
        let pick = roll(12);
        let event = match pick {
            // No more workers once the boards are full: move one on instead.
            0..=2 if active >= CROWD => 1,
            0..=2 => 0,
            3..=5 => 1,
            6 | 7 => 2,
            8 => 3,
            9 => 5,
            _ if ready == 0 => 2,
            _ => 4,
        };
        // Too many waiting to ship: merge one.
        let event = if ready > 6 { 4 } else { event };
        // The task that has waited longest in a column, if it has been
        // there for at least `age` seconds. Work takes time: nothing moves
        // on right after it arrived, and the oldest goes first.
        let any = |cards: &mut Vec<Card>, column: Kind, age: u64| -> Option<usize> {
            cards
                .iter()
                .enumerate()
                .filter(|(_, c)| {
                    c.kind == column && !c.merged && !c.needs_user && now >= c.updated + age
                })
                // Checks must have finished before a pull request moves.
                .filter(|(_, c)| {
                    column != Kind::InReview
                        || c.pr
                            .as_ref()
                            .is_none_or(|pr| pr.checks_passed >= pr.checks_total)
                })
                .min_by_key(|(_, c)| (c.updated, c.id))
                .map(|(index, _)| index)
        };
        match event {
            // A pull request opens: the task goes to checking.
            1 => {
                if let Some(index) = any(&mut project.cards, Kind::Working, 9) {
                    let card = &mut project.cards[index];
                    let total = 12 + (card.id % 5) as u32 * 8;
                    card.pr = Some(model::PrInfo {
                        number: card.id + 300,
                        branch: card.branch.clone(),
                        state: "OPEN".to_owned(),
                        review: String::new(),
                        mergeable: "MERGEABLE".to_owned(),
                        checks_total: total,
                        checks_passed: 0,
                        checks_failed: 0,
                    });
                    card.kind = Kind::InReview;
                    card.label = format!("0/{total} passed");
                    card.updated = now;
                }
            }
            // Checks are green: ready to ship.
            2 => {
                if let Some(index) = any(&mut project.cards, Kind::InReview, 5) {
                    let card = &mut project.cards[index];
                    if let Some(pr) = &mut card.pr {
                        pr.checks_passed = pr.checks_total;
                        pr.checks_failed = 0;
                        pr.review = "APPROVED".to_owned();
                    }
                    card.kind = Kind::Ready;
                    card.label = "Mergeable".to_owned();
                    card.updated = now;
                }
            }
            // Something went wrong: the task needs a look.
            3 => {
                if count(&project.cards, Kind::NeedsYou) < 6
                    && let Some(index) = any(&mut project.cards, Kind::InReview, 5)
                {
                    let card = &mut project.cards[index];
                    let what =
                        ["CI failing", "Changes requested", "Merge conflict"][card.id as usize % 3];
                    if let Some(pr) = &mut card.pr {
                        pr.checks_failed = u32::from(what == "CI failing") * 2;
                        if what == "Changes requested" {
                            pr.review = "CHANGES_REQUESTED".to_owned();
                        }
                    }
                    card.kind = Kind::NeedsYou;
                    card.label = what.to_owned();
                    card.updated = now;
                }
            }
            // The worker picks the problem up again.
            5 => {
                if let Some(index) = any(&mut project.cards, Kind::NeedsYou, 7) {
                    let card = &mut project.cards[index];
                    card.kind = Kind::Working;
                    card.label = "Fixing it".to_owned();
                    card.updated = now;
                }
            }
            // A task is merged: it ships with a little celebration.
            4 => {
                if let Some(index) = any(&mut project.cards, Kind::Ready, 4) {
                    let card = &mut project.cards[index];
                    let worker = card.worker;
                    card.merged = true;
                    card.merged_at = now;
                    card.kind = Kind::Shipped;
                    card.label = "Merged".to_owned();
                    card.updated = now;
                    if let Some(issue) = card.issue {
                        let (repo, title) = (card.repo, card.title.clone());
                        queue::merged(project, repo, issue, &title);
                    }
                    project.agents.retain(|a| a.id != worker);
                }
            }
            // A new worker is born.
            _ => {
                let repo = roll(project.repos.len());
                let Some(lead) = project.lead_of(repo).map(|a| (a.id, a.name.clone())) else {
                    return;
                };
                let title = format!(
                    "{} {}",
                    VERBS[roll(VERBS.len())],
                    THINGS[roll(THINGS.len())]
                );
                let card_id = project.next();
                let worker_id = project.next();
                let specs = &project.worker_specs;
                let spec = if specs.is_empty() {
                    project.chief_spec.clone()
                } else {
                    specs[roll(specs.len())].clone()
                };
                let mut worker = Agent::new(
                    worker_id,
                    format!("worker:{card_id}"),
                    Role::Worker {
                        repo,
                        card: card_id,
                    },
                    spec,
                    PathBuf::new(),
                );
                worker.busy = true;
                worker.push(Who::From(lead.1), &title);
                project.agents.push(worker);
                project.cards.push(Card {
                    id: card_id,
                    repo,
                    branch: model::slug(&title),
                    title,
                    worktree: PathBuf::new(),
                    worker: worker_id,
                    issue: Some(card_id + 200),
                    pr: None,
                    kind: Kind::Working,
                    label: "Setting up".to_owned(),
                    updated: now,
                    needs_user: false,
                    needs_label: String::new(),
                    done: false,
                    finished: Some(false),
                    last_alert: String::new(),
                    fix_attempts: 0,
                    merged: false,
                    merged_at: 0,
                    closed: false,
                    reopen_issue: false,
                    review: Default::default(),
                    told: Vec::new(),
                    metrics: Default::default(),
                    design: Default::default(),
                    marks: Default::default(),
                });
                if live {
                    self.births.push(Birth {
                        project: 0,
                        lead: lead.0,
                        card: card_id,
                        at: Instant::now(),
                    });
                }
            }
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let label = slow::label(&message);
        slow::timed("update", label, || self.update_timed(message))
    }

    fn update_timed(&mut self, message: Message) -> Task<Message> {
        if matches!(
            message,
            Message::Mouse(_)
                | Message::Wheel(_)
                | Message::Escape
                | Message::Input(_)
                | Message::Send
                | Message::OpenCard(_)
                | Message::OpenThread(_)
                | Message::TalkAboutCard(_)
        ) && !self.demo
        {
            self.note_presence();
        }
        // "Saved" shows beside the control that saved, and only after it did.
        let mark = match &message {
            Message::RepoWorkers(index, _)
            | Message::RepoWorkersAuto(index)
            | Message::RepoSeed(index)
            | Message::RepoSeedWorkers(index)
            | Message::ManagedSeedAllow(index)
            | Message::SeedFolderAdd(index)
            | Message::SeedFolderRemove(index, _) => self.repo_path(*index).map(Saved::Repo),
            _ => saved_by(
                &message,
                self.settings.as_ref().is_some_and(|s| s.confirm_reset),
            ),
        };
        let repos = |app: &App| {
            app.state
                .projects
                .iter()
                .map(|p| p.repos.len())
                .sum::<usize>()
        };
        let before = repos(self);
        self.refused = false;
        let task = self.update_inner(message);
        let (refused, changed) = (self.refused, repos(self) != before);
        if changed {
            self.forget_gone_repos();
        }
        if let Some(settings) = &mut self.settings {
            if let Some(mark) = mark
                && !refused
                && !changed
            {
                settings.saved = Some(mark);
            }
        }
        task
    }

    /// The user did something. After a long quiet time, build the away
    /// digest first. Nothing here starts an agent turn.
    pub(crate) fn note_presence(&mut self) {
        let (last, now) = (self.state.last_active, model::now());
        if last == now {
            return;
        }
        if digest::away(last, now) {
            let old = std::mem::take(&mut self.digests);
            self.digests = digest::update_all(&self.state.projects, last, old);
        }
        self.state.last_active = now;
        // Saved at most once a minute, so a restart sees a recent time.
        if now.saturating_sub(self.active_saved) >= 60 {
            self.active_saved = now;
            self.save();
        }
    }

    /// Makes the periodic progress report of each project that is due. It
    /// is built from the board; no agent is asked or started. The time of
    /// the last report is not saved: after a restart the clock starts over,
    /// and the away digest covers the time the app was closed.
    pub(crate) fn progress_reports(&mut self) {
        let now = model::now();
        for project in &self.state.projects {
            let key = project.key;
            let Some(entry) = self.report_at.iter_mut().find(|(k, _)| *k == key) else {
                self.report_at.push((key, now));
                continue;
            };
            let old = self.reports.iter().find(|(k, _)| *k == key).map(|(_, d)| d);
            if let Some(digest) = digest::report(project, project.report_minutes, entry.1, now, old)
            {
                entry.1 = now;
                self.reports.retain(|(k, _)| *k != key);
                self.reports.push((key, digest));
            }
        }
    }

    /// Drops typed names and the marker of repos that are no longer open.
    fn forget_gone_repos(&mut self) {
        let open: Vec<PathBuf> = self
            .state
            .current
            .and_then(|pi| self.state.projects.get(pi))
            .map(|p| p.repos.iter().map(|r| r.path.clone()).collect())
            .unwrap_or_default();
        if let Some(settings) = &mut self.settings {
            settings.repo_names.retain(|path, _| open.contains(path));
            if matches!(&settings.saved, Some(Saved::Repo(path)) if !open.contains(path)) {
                settings.saved = None;
            }
        }
    }

    /// The path of a repo row of the open project.
    fn repo_path(&self, index: usize) -> Option<PathBuf> {
        let project = self.state.projects.get(self.state.current?)?;
        project.repos.get(index).map(|r| r.path.clone())
    }

    fn update_inner(&mut self, message: Message) -> Task<Message> {
        // These alone change no card's state.
        let board_change = !matches!(
            message,
            Message::Tick
                | Message::Beat
                | Message::Palette(_)
                | Message::Frame
                | Message::LaneScrolled(..)
                | Message::BoardScrolled(_)
                | Message::Mouse(_)
                | Message::Ctrl(_)
                | Message::Wheel(_)
                | Message::WindowFocus(..)
                | Message::Minimized(_)
                | Message::Run(.., RunEvent::Delta(_))
        );
        if board_change {
            self.strip.changed();
        }
        let check_palette = self.palette.open
            && (board_change
                || matches!(message, Message::Tick | Message::Beat | Message::Palette(_)));
        // News from the GitHub threads may give the orchestrator a message to
        // act on, so it must start a turn like after any other change.
        let news = if matches!(message, Message::Tick | Message::Beat) {
            self.take_repo_events()
        } else {
            Task::none()
        };
        let project = self.project().map(|p| p.key);
        let chat = (self.selected, self.thread);
        let task = self.apply(message);
        let changed_project = self.project().map(|p| p.key) != project;
        if changed_project || chat != (self.selected, self.thread) {
            // Entry ids belong to one chat. Never reuse a pending move in another.
            self.moving = None;
            self.chat_rows.texts.deselect();
            // What "Jump to latest" counts starts again in the new list.
            self.chat_rows.away = None;
        }
        // A deletion can put a different project at the very same index.
        // Drop both the cached rows and their expansion before the next draw.
        if changed_project {
            self.strip = Default::default();
        }
        if check_palette && self.palette.open {
            self.refresh_palette();
        }
        self.sync_texts();
        let kept = ui::chat::keep(self);
        Task::batch([news, task, kept])
    }

    /// Keeps the chat's selectable text in step with the chat on screen.
    fn sync_texts(&mut self) {
        let agent = self
            .state
            .current
            .and_then(|index| self.state.projects.get(index))
            .zip(self.selected)
            .and_then(|(project, id)| project.agent(id));
        if self.state.old_chat {
            let entries = agent.map(|a| a.transcript.as_slice()).unwrap_or_default();
            self.texts
                .sync(&entries[entries.len().saturating_sub(ui::CHAT_SHOWN)..]);
        } else {
            ui::chat::sync(self);
        }
    }

    fn apply(&mut self, message: Message) -> Task<Message> {
        let navigating = matches!(
            message,
            Message::ChatWith(_)
                | Message::SelectAgent(_)
                | Message::ShowLead(..)
                | Message::OpenAgent(_)
                | Message::SelectProject(_)
                | Message::OpenThread(_)
        );
        let before = navigating.then(|| self.draft_key());
        let task = self.apply_message(message);
        self.fix_thread();
        if let Some(old) = before {
            self.switch_draft(old);
        }
        task
    }

    // Only the orchestrator has threads. Returning to a worker from any
    // card should bring back the same editor, including its cursor.
    fn draft_key(&self) -> Option<DraftKey> {
        let (project, agent, mut thread) = self.here()?;
        if self.project()?.chief()?.id != agent {
            thread = model::Thread::General;
        }
        Some((project, agent, thread))
    }

    fn switch_draft(&mut self, old: Option<DraftKey>) {
        let new = self.draft_key();
        if old == new {
            return;
        }
        let mut draft = new.and_then(|k| self.drafts.remove(&k)).unwrap_or_default();
        std::mem::swap(&mut self.input, &mut draft.input);
        std::mem::swap(&mut self.editor, &mut draft.editor);
        std::mem::swap(&mut self.images, &mut draft.images);
        std::mem::swap(&mut self.quote, &mut draft.quote);
        if let Some(key) = old
            && (!draft.input.is_empty() || !draft.images.is_empty() || draft.quote.is_some())
        {
            self.drafts.insert(key, draft);
        }
    }

    /// The thread the orchestrator chat shows: General when it is of another
    /// project, or its card has no thread of its own.
    /// The project, agent and thread of the chat that is open.
    fn here(&self) -> Option<(u64, AgentId, model::Thread)> {
        Some((self.project()?.key, self.selected?, self.open_thread()))
    }

    /// Where Up and Down are in the history of the chat on screen.
    pub fn walk_here(&self) -> Option<&history::Walk> {
        let (key, walk) = self.walk.as_ref()?;
        (Some(key) == self.draft_key().as_ref()).then_some(walk)
    }

    /// The quoted words, only while the chat they were made in is open.
    pub fn quote_here(&self) -> Option<&str> {
        let quoted = self.quote.as_ref()?;
        (self.here()? == (quoted.project, quoted.agent, quoted.thread))
            .then_some(quoted.words.as_str())
    }

    /// What the agent and other agents said in the open chat, as it shows
    /// them, oldest first: what Ctrl+R quotes.
    fn replies_here(&self) -> Vec<(u64, &str)> {
        ui::chat::replies(self)
    }

    /// Takes the quote out; words from another chat are dropped, not sent.
    fn take_quote(&mut self) -> Option<String> {
        let here = self.quote_here().map(str::to_owned);
        self.quote = None;
        here
    }

    /// The cards the "Move to card..." picker shows now, best match first.
    fn move_choices(&self) -> Vec<&model::Card> {
        match (self.project(), &self.moving) {
            (Some(project), Some(pick)) => ui::threads::choices(project, &pick.query),
            _ => Vec::new(),
        }
    }

    pub fn open_thread(&self) -> model::Thread {
        match self.project() {
            Some(p) if p.key == self.thread_project => p.home(self.thread),
            _ => model::Thread::General,
        }
    }

    /// Goes back to General when the open thread went away, and marks the
    /// one that was open as read, in the project it belonged to.
    fn fix_thread(&mut self) {
        let key = self.project().map(|p| p.key);
        if key == Some(self.thread_project) && self.open_thread() == self.thread {
            return;
        }
        let old = (self.thread_project, self.thread);
        self.thread = model::Thread::General;
        self.thread_project = key.unwrap_or(0);
        if let Some(project) = self.state.projects.iter_mut().find(|p| p.key == old.0) {
            project.mark_read(old.1);
        }
    }

    fn apply_message(&mut self, message: Message) -> Task<Message> {
        // The demo only shows the screen: picking things works, nothing else.
        if self.demo
            && !matches!(
                message,
                Message::Tick
                    | Message::Beat
                    | Message::Quit
                    | Message::SelectAgent(_)
                    | Message::ShowLead(..)
                    | Message::ArchivedThreads
                    | Message::OpenThread(_)
                    | Message::TalkAboutCard(_)
                    | Message::Select(..)
                    | Message::Input(_)
                    | Message::Focus(_)
                    | Message::OpenCard(_)
                    | Message::AskRemove(_)
                    | Message::ClosePopup
                    | Message::ChatWith(_)
                    | Message::OpenSettings
                    | Message::CloseSettings
                    | Message::SettingsPage(_)
                    | Message::ExitDemo
                    | Message::Mouse(_)
                    | Message::Ctrl(_)
                    | Message::Wheel(_)
                    | Message::BoardScrolled(_)
                    | Message::LaneScrolled(..)
                    | Message::FoldColumn(..)
                    | Message::JumpTo(_)
                    | Message::ToggleMotion
                    | Message::SetProfile(_)
                    | Message::TogglePane(_)
                    | Message::ToggleMap
                    // Updating is about the app itself, so it works in the
                    // demo too.
                    | Message::UpdateFound(_)
                    | Message::CheckUpdate
                    | Message::RefreshAll
                    | Message::UpdateNow
                    | Message::Updated(_)
                    | Message::Resized(_)
                    | Message::WindowFocus(..)
                    | Message::Minimized(_)
                    | Message::ModelSearch(_)
                    | Message::Plan(_)
                    | Message::ToggleOlder(_)
                    | Message::ToggleArchive(_)
                    | Message::ArchiveSearch(_)
                    | Message::ArchiveCard(..)
                    | Message::Frame
                    | Message::ToggleTree
                    | Message::OpenAgent(_)
                    | Message::ShowPage(_)
                    | Message::Edit(_)
                    | Message::Recall(_)
                    | Message::PasteKey
                    | Message::ImagePasted(..)
                    | Message::PasteText(_)
                    | Message::RemoveImage(_)
                    | Message::QuoteWords(_)
                    | Message::RemoveQuote
                    | Message::EditSent(..)
                    | Message::QuoteReply
                    | Message::OpenImage(_)
                    | Message::ToggleSteps(..)
                    | Message::ChatScrolled(..)
                    | Message::ChatMeasured(..)
                    | Message::Chat(_)
                    | Message::PrTalk(..)
                    | Message::FitBoard
                    | Message::Zoom(_)
                    | Message::BoardZoom(_)
                    | Message::Grab(_)
                    | Message::Peek(_)
                    | Message::Copy(_)
                    | Message::AskChief(_)
                    | Message::Suggest(_)
                    | Message::SelectProject(_)
                    | Message::OpenQuestion(..)
                    | Message::StripMore
                    | Message::SelectRepo(_, _)
                    | Message::Escape
                    | Message::Shortcut(_)
                    | Message::Palette(_)
                    // "Move to card..." opens and searches; moving stays off.
                    | Message::MovePick(_)
                    | Message::MoveSearch(_)
                    | Message::MoveStep(_)
                    | Message::MoveHover(_)
                    | Message::Help
                    | Message::Tab(_)
                    | Message::Bench(_)
            )
        {
            return Task::none();
        }
        match message {
            tick @ (Message::Tick | Message::Beat) => {
                if !self.demo {
                    self.note_save_trouble(store::save_failing());
                }
                let step = match tick {
                    Message::Beat => self.beats_since_tick() * SLOW_STEPS,
                    _ => self.beat_steps(),
                };
                self.tick_at = Instant::now();
                let before = self.ticks;
                if !self.lives.is_empty() && (before..before + step).any(|n| n.is_multiple_of(30)) {
                    close_idle_lives(
                        &mut self.lives,
                        &mut self.ending,
                        &self.turns,
                        LIVE_IDLE,
                        usize::MAX,
                    );
                }
                self.ticks += step;
                let ticks = self.ticks;
                if crossed(before, ticks, HOUR_TICKS, 0) && !self.demo {
                    self.kick_managed_seeds();
                }
                self.grow_bars();
                // Timers that fall in the same (slow) tick all run: their
                // tasks are batched, none returns early and drops the rest.
                let mut tasks = Vec::new();
                self.tick_steps();
                self.pulses.retain(|pulse| pulse.at.elapsed() < PULSE);
                if self
                    .check_result_at
                    .is_some_and(|at| at.elapsed() > Duration::from_secs(5))
                {
                    self.check_result_at = None;
                }
                self.births.retain(|birth| birth.at.elapsed() < BIRTH);
                if !self.sliding() {
                    self.last_frame = Instant::now();
                }
                // `--big` holds still, for speed checks.
                if self.demo && !demo::big() {
                    if before < BORN_TICK && ticks >= BORN_TICK && !self.born_later.is_empty() {
                        self.state.projects[0].columns = std::mem::take(&mut self.born_later);
                    }
                    // `--ended` holds the demo still, then ends its cards after a
                    // moment, so only their way to the done column moves.
                    if demo::still()
                        || std::env::args()
                            .any(|arg| {
                                matches!(
                                    arg.as_str(),
                                    "--archived" | "--retry" | "--edit" | "--diff"
                                )
                            })
                    {
                        // Keep empty projects empty and the sample archive intact.
                        // `--diff` keeps its worker's card where it is.
                        // The animated demo removes merged cards after three seconds.
                    } else if !std::env::args().any(|arg| arg == "--ended") {
                        self.demo_tick();
                    } else if before < END_AT && ticks >= END_AT {
                        demo::end_cards(&mut self.state.projects[0]);
                    }
                    demo::sync(&mut self.state.projects[0]);
                    // `--quote` shows a quote-reply in the open chat once the
                    // demo has settled: one sent earlier, then Ctrl+R once.
                    if before < END_AT
                        && ticks >= END_AT
                        && std::env::args().any(|arg| arg == "--quote")
                    {
                        demo::quote_reply(self);
                    }
                }
                // Some card states depend on time passing, so look again now and then.
                if crossed(before, ticks, 60, 0) && !self.demo {
                    let mut changed = false;
                    for project in &mut self.state.projects {
                        // A task done without a pull request leaves the board.
                        changed |= card_tools::retire_done(project, model::now()) > 0;
                        project.refresh_cards();
                        // A column where cards sit too long: the orchestrator hears it.
                        changed |= column_time::watch(project, model::now());
                    }
                    if changed {
                        self.save();
                    }
                }
                if crossed(before, ticks, 60, 0) && !self.demo {
                    self.progress_reports();
                }
                self.watch_cards();
                self.strip.tick(
                    crossed(before, ticks, 15, 0),
                    &self.state.projects,
                    self.state.current,
                );
                // About once a second: retries after a limit, and the watchdog.
                if crossed(before, ticks, 30, 7) && !self.demo {
                    tasks.push(self.resume_tick());
                    tasks.extend(self.cut_waiting_leads(Instant::now()));
                }
                // About twice a minute: are the cards' folders still there?
                // Every few seconds while the settings are open: a build may
                // have ended since the page was drawn last.
                if crossed(before, ticks, 150, 20) && !self.demo && self.settings.is_some() {
                    tasks.push(self.seed_info_task());
                }
                if crossed(before, ticks, 900, 45) && !self.demo && !self.looking {
                    tasks.push(self.look_at_folders());
                }
                // Windows reports a zero size. Elsewhere ask the unfocused
                // window once a second. Unchanged replies need no rebuild.
                if !cfg!(windows)
                    && let Some(id) = self.poll_window
                    && crossed(before, ticks, 30, 13)
                {
                    let hidden = self.hidden;
                    tasks.push(iced::window::is_minimized(id).then(move |answer| {
                        if answer == Some(hidden) {
                            Task::none()
                        } else {
                            Task::done(Message::Minimized(answer))
                        }
                    }));
                }
                let key = Some((
                    self.state.current,
                    self.focus,
                    self.page == Page::Board,
                    self.settings.is_some(),
                    self.form.is_some(),
                    // The board appears when the columns are set up.
                    self.project().is_some_and(|p| p.columns.is_empty()),
                ));
                // `--demo --fit` presses the Fit button by itself once the
                // window has settled (used for recordings).
                if self.demo
                    && (before + 1..=ticks).any(|n| n == 60 || n == 270)
                    && std::env::args().any(|arg| arg == "--fit")
                {
                    tasks.push(self.update(Message::FitBoard));
                }
                if key != self.view_key {
                    // Another project, or the columns just appeared: the
                    // board starts at its resting place. A focus change
                    // does not move it; coming back from a page, a form or
                    // the settings gives it its old offset back.
                    let (fresh, back) = match (self.view_key, key) {
                        (Some(old), Some(new)) => (
                            old.0 != new.0 || old.5 != new.5,
                            // The board was replaced by a page, a form or
                            // the settings, and is back.
                            (!old.2 || old.3 || old.4) && new.2 && !new.3 && !new.4,
                        ),
                        _ => (true, false),
                    };
                    self.view_key = key;
                    if fresh {
                        self.board_at = self.home();
                        tasks.push(iced::widget::operation::scroll_to(BOARD, self.home()));
                    } else if back {
                        self.board_at.x = self.board_x();
                        tasks.push(iced::widget::operation::scroll_to(BOARD, self.board_at));
                    }
                }
                // A queued task may be free to start, say after a restart or
                // when the user allows more workers.
                if crossed(before, ticks, 60, 30)
                    && !self.demo
                    && let Some(pi) = (0..self.state.projects.len())
                        .find(|pi| !queue::ready(&self.state.projects[*pi]).is_empty())
                {
                    tasks.push(self.after_change(pi));
                }
                // Look for a newer release soon after the start, and then
                // every six hours.
                if crossed(before, ticks, 650_000, 90) {
                    tasks.push(Task::perform(
                        async {
                            tokio::task::spawn_blocking(update::check)
                                .await
                                .unwrap_or_else(|_| Err("The check stopped.".to_owned()))
                        },
                        Message::UpdateFound,
                    ));
                }
                // Read the subscriptions' usage soon after the start, and
                // then every five minutes.
                if crossed(before, ticks, 9000, 45) && !self.demo && self.state.show_usage {
                    tasks.push(Task::perform(usage::fetch(), Message::Usage));
                }
                if !self.demo {
                    tasks.push(self.poll_wanted());
                }
                if crossed(before, ticks, self.poll_ticks(), 0) && !self.demo {
                    tasks.push(self.poll_all());
                    tasks.push(self.heartbeat());
                }
                Task::batch(tasks)
            }
            Message::Focus(repo) => {
                self.focus = repo;
                Task::none()
            }
            Message::DismissDigest => {
                if let Some(key) = self.project().map(|p| p.key) {
                    self.digests.retain(|(k, _)| *k != key);
                    self.reports.retain(|(k, _)| *k != key);
                }
                Task::none()
            }
            Message::OpenCard(card) => {
                self.cancel_ask = None;
                self.remove_ask = None;
                self.popup = Some((card, Instant::now()));
                self.popup_github = self.project().and_then(|project| {
                    let item = project.cards.iter().find(|c| c.id == card)?;
                    let repo = project.repos.get(item.repo)?;
                    if self.demo {
                        // The sample repos are not real; show what links look like.
                        return Some(format!("acme/{}", repo.name));
                    }
                    match setup::inspect(&repo.path.display().to_string()) {
                        setup::RepoCheck::Good(name) => Some(name),
                        _ => None,
                    }
                });
                // Fetch what was said on the pull request, if there is one.
                self.popup_talk.clear();
                let wanted = self.project().and_then(|project| {
                    let item = project.cards.iter().find(|c| c.id == card)?;
                    let number = item.pr.as_ref()?.number;
                    Some((project.repos.get(item.repo)?.path.clone(), number))
                });
                match wanted {
                    Some(_) if self.demo => {
                        self.popup_talk = vec![
                            (
                                "lead:web".to_owned(),
                                "The price is shown without the currency. Please use the shared `formatMoney` helper.".to_owned(),
                            ),
                            (
                                "worker".to_owned(),
                                "Fixed in the last commit, and added a test for it.".to_owned(),
                            ),
                            ("lead:web".to_owned(), "Looks good now. Approved.".to_owned()),
                        ];
                        Task::none()
                    }
                    Some((repo, number)) => {
                        Task::perform(github::pr_talk(repo, number), move |talk| {
                            Message::PrTalk(card, talk.unwrap_or_default())
                        })
                    }
                    None => Task::none(),
                }
            }
            Message::PrTalk(card, talk) => {
                if self.popup.is_some_and(|(open, _)| open == card) {
                    self.popup_talk = talk;
                }
                Task::none()
            }
            Message::ClosePopup => {
                for project in &mut self.state.projects {
                    project
                        .agents
                        .iter_mut()
                        .for_each(|a| a.remove_warned = false);
                }
                self.cancel_ask = None;
                self.remove_ask = None;
                self.popup = None;
                self.agent_popup = None;
                Task::none()
            }
            Message::Ctrl(held) => {
                self.ctrl = held;
                Task::none()
            }
            Message::Wheel(lines) => {
                // Ctrl + wheel makes the boards bigger or
                // smaller. The wheel also scrolled the area, so put it back.
                if self.ctrl && lines != 0.0 {
                    self.step_board_zoom(if lines > 0.0 { 1 } else { -1 });
                    return iced::widget::operation::scroll_to(BOARD, self.board_at);
                }
                Task::none()
            }
            Message::BoardZoom(step) => {
                self.step_board_zoom(step);
                Task::none()
            }
            Message::LaneScrolled(repo, column, at) => {
                self.lane_at.insert((repo, column), at);
                Task::none()
            }
            Message::FoldColumn(id, folded) => self.edit_project(|p| {
                if let Some(column) = p.columns.iter_mut().find(|c| c.id == id) {
                    column.folded = Some(folded);
                }
            }),
            Message::JumpTo(x) => {
                self.board_at.x = x;
                iced::widget::operation::scroll_to(BOARD, self.board_at)
            }
            Message::ToggleMotion => {
                self.state.reduce_motion = !self.state.reduce_motion;
                if self.state.reduce_motion {
                    self.clear_flights();
                }
                self.save();
                Task::none()
            }
            Message::FitBoard => {
                self.state.board_zoom = self.fit.get();
                self.save();
                self.board_at = self.home();
                iced::widget::operation::scroll_to(BOARD, self.home())
            }
            Message::ShowPage(page) => {
                self.page = page;
                if page == Page::Board {
                    return Task::none();
                }
                if !self.demo {
                    return self.load_plan(false);
                }
                self.issues.clear();
                let Some(project) = self.project() else {
                    return Task::none();
                };
                self.issues = demo::issues(project);
                // `--refreshing` shows the line as it is while GitHub is asked.
                let refreshing = std::env::args().any(|arg| arg == "--refreshing");
                let repos = self.project().map(|project| {
                    let paths = project.repos.iter().map(|repo| repo.path.clone());
                    paths.collect::<Vec<_>>()
                });
                let age = if refreshing { 120 } else { 0 };
                self.plan
                    .sample(&repos.unwrap_or_default(), model::now() - age, refreshing);
                Task::none()
            }
            Message::Issues(path, found) => self.plan_arrived(path, found),
            Message::RefreshPlan => self.load_plan(true),
            Message::OpenAgent(id) => {
                self.selected = Some(id);
                self.agent_popup = Some((id, Instant::now()));
                Task::none()
            }
            Message::QuickChief(spec) => {
                self.quick_settings(|settings| settings.chief = spec);
                Task::none()
            }
            Message::QuickLead(id, choice) => self.edit_project(|project| {
                let spec = match &choice {
                    Some(label) => ModelSpec::parse(label),
                    None => Some(project.chief_spec.clone()),
                };
                if let Some(spec) = spec
                    && let Some(agent) = project.agent_mut(id)
                    && matches!(agent.role, Role::Lead { .. })
                {
                    agent.set_spec(spec);
                    agent.lead_override = choice.is_some();
                }
            }),
            Message::QuickWorker(spec) => {
                self.quick_settings(|settings| {
                    let mut picked: Vec<String> = settings
                        .workers
                        .split(',')
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect();
                    let before = picked.clone();
                    model::toggle_model(&mut picked, spec);
                    if picked.is_empty() {
                        picked = before;
                    }
                    settings.workers = picked.join(", ");
                });
                Task::none()
            }
            Message::ToggleTree => {
                self.tree_open = !self.tree_open;
                Task::none()
            }
            Message::RefreshAll => Task::batch([
                Task::done(Message::PollGithub),
                // At once, so the button shows it is checking in this frame.
                self.update(Message::CheckUpdate),
                if self.page == Page::Plan {
                    Task::done(Message::RefreshPlan)
                } else {
                    Task::none()
                },
            ]),
            Message::CheckUpdate => {
                if self.checking {
                    return Task::none();
                }
                self.checking = true;
                self.checked = false;
                self.check_failed = false;
                self.check_result_at = None;
                self.update_error = None;
                Task::perform(
                    async {
                        tokio::task::spawn_blocking(update::check)
                            .await
                            .unwrap_or_else(|_| Err("The check stopped.".to_owned()))
                    },
                    Message::UpdateFound,
                )
            }
            Message::UpdateFound(release) => {
                // A failed look by hand says so; a failed look in the
                // background stays quiet and keeps what was known.
                match release {
                    Ok(release) => {
                        self.checked = true;
                        self.update_error = None;
                        self.update = release;
                    }
                    Err(error) if self.checking => {
                        self.update_error = Some(error);
                        self.check_failed = true;
                    }
                    Err(_) => {}
                }
                if self.checking {
                    self.check_result_at = Some(Instant::now());
                }
                self.checking = false;
                Task::none()
            }
            Message::UpdateNow => {
                let Some(release) = self.update.clone() else {
                    return Task::none();
                };
                if self.updating {
                    return Task::none();
                }
                self.updating = true;
                self.update_error = None;
                self.save();
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || update::install(&release, true))
                            .await
                            .unwrap_or_else(|error| Err(error.to_string()))
                    },
                    Message::Updated,
                )
            }
            Message::Updated(result) => {
                self.updating = false;
                match result {
                    // The new version is running: this one closes.
                    Ok(()) => {
                        let _ = EXIT_REASON.set("event loop ended: update installed");
                        self.halt_all();
                        exit_when_ended()
                    }
                    Err(error) => {
                        self.update_error = Some(error);
                        Task::none()
                    }
                }
            }
            Message::LfsKnown => {
                let all = (0..self.state.projects.len()).map(|pi| self.pump(pi, None));
                Task::batch(all.collect::<Vec<_>>())
            }
            Message::Usage(usage) => {
                self.usage = usage;
                Task::none()
            }
            Message::ToggleOldChat => {
                self.state.old_chat = !self.state.old_chat;
                // Where the one view was scrolled means nothing to the other.
                self.chat_rows = Default::default();
                self.save();
                Task::none()
            }
            Message::ToggleUsage => {
                self.state.show_usage = !self.state.show_usage;
                self.save();
                if self.state.show_usage {
                    Task::perform(usage::fetch(), Message::Usage)
                } else {
                    self.usage.clear();
                    Task::none()
                }
            }
            Message::Resized(size) => {
                // Windows says size 0 when the window is minimised. That
                // only hides the screen: the board stays where it was.
                self.set_hidden(size.width < 1.0 || size.height < 1.0);
                if self.hidden {
                    return Task::none();
                }
                // The same size again (some systems say it on a focus or a
                // state change) is no reason to move the board.
                self.window_scale = self.scale();
                if self.window.replace(size) == Some(size) {
                    return Task::none();
                }
                // A rail opened by hand folds again in the new size.
                self.peek = [false, false];
                self.grabbed = None;
                self.layout_panes();
                self.board_at = self.home();
                iced::widget::operation::scroll_to(BOARD, self.home())
            }
            Message::ToggleMap => {
                self.state.show_map = !self.state.show_map;
                self.save();
                self.board_at = self.home();
                iced::widget::operation::scroll_to(BOARD, self.home())
            }
            Message::WindowFocus(id, focused) => {
                self.poll_window = (!focused).then_some(id);
                if focused {
                    self.set_hidden(false);
                } else {
                    self.grabbed = None;
                    self.cursor = None;
                }
                Task::none()
            }
            Message::Minimized(answer) => {
                // A reply can arrive after focus was restored. It must not
                // hide the window again when there will be no further poll.
                if self.poll_window.is_some() {
                    match answer {
                        Some(hidden) => self.set_hidden(hidden),
                        None => self.poll_window = None,
                    }
                }
                Task::none()
            }
            Message::Frame if self.hidden => Task::none(),
            Message::Frame => {
                // Between ticks, move sliding things by the real time that
                // passed, so they glide on every screen frame.
                let passed = self.last_frame.elapsed().as_secs_f32().min(0.05);
                self.last_frame = Instant::now();
                self.slide(passed);
                Task::none()
            }
            Message::ModelSearch(words) => {
                self.model_search = words;
                Task::none()
            }
            Message::Plan(msg) => self.plan_input(msg),
            Message::ToggleOlder(lane) => {
                if let Some(project) = self.state.current
                    && !self.older_open.remove(&(project, lane))
                {
                    self.older_open.insert((project, lane));
                }
                Task::none()
            }
            Message::ToggleArchive(lane) => {
                if let Some(project) = self.state.current
                    && !self.archive_open.remove(&(project, lane))
                {
                    self.archive_open.insert((project, lane));
                }
                self.archive_search.clear();
                Task::none()
            }
            Message::ArchiveSearch(words) => {
                self.archive_search = words;
                Task::none()
            }
            Message::ArchiveCard(id, away) => {
                if let Some(project) = self.state.current {
                    card_tools::archive(&mut self.state.projects[project], id, away);
                    self.save();
                }
                Task::none()
            }
            Message::TogglePane(side) => {
                let at = side as usize;
                // A rail clicked open folds back to its rail first.
                if self.peek[at] {
                    self.peek[at] = false;
                    self.layout_panes();
                    return Task::none();
                }
                let open = match side {
                    Side::Left => &mut self.state.sidebar_open,
                    Side::Right => &mut self.state.chat_open,
                };
                let opening = !*open;
                *open = opening;
                self.layout_panes();
                if opening {
                    self.reveal_rail(side);
                }
                self.save();
                Task::none()
            }
            Message::Peek(side) => {
                self.reveal_rail(side);
                Task::none()
            }
            Message::BoardScrolled(at) => {
                if !self.ctrl {
                    self.board_at = at;
                }
                Task::none()
            }
            Message::Grab(side) => {
                // A click without movement must not replace the saved width
                // with the narrower width currently on screen.
                self.grabbed = Some(side);
                Task::none()
            }
            Message::Copy(text) => {
                self.notice = Some("Copied.".to_owned());
                iced::clipboard::write(text)
            }
            Message::AskChief(_) | Message::Suggest(_)
                if !self.input.is_empty()
                    || !self.images.is_empty()
                    || self.quote_here().is_some() =>
            {
                // Keep the recipient and thread of the existing draft as well.
                self.state.chat_open = true;
                self.notice = Some(words::KEEP_DRAFT.to_owned());
                focus::composer()
            }
            Message::AskChief(words) => {
                if let Some(chief) = self.project().and_then(Project::chief).map(|a| a.id) {
                    let _ = self.apply(Message::SelectAgent(chief));
                }
                self.state.chat_open = true;
                if self.thread != model::Thread::General {
                    let _ = self.update(Message::OpenThread(model::Thread::General));
                }
                self.update(Message::Suggest(words))
            }
            Message::Suggest(words) => {
                let _ = self.update(Message::Input(words));
                focus::composer()
            }
            Message::Select(key, part, action) => {
                self.texts.perform(key, part, action);
                Task::none()
            }
            Message::Mouse(event) => {
                use iced::mouse::{Button, Event};
                match event {
                    Event::ButtonPressed(Button::Middle) => self.panning = true,
                    Event::ButtonReleased(Button::Middle) => self.panning = false,
                    Event::ButtonReleased(Button::Left) => {
                        if self.grabbed.take().is_some() {
                            self.save();
                        }
                    }
                    Event::CursorLeft => {
                        self.panning = false;
                        self.cursor = None;
                    }
                    Event::CursorMoved { position } => {
                        let Some(last) = self.cursor.replace(position) else {
                            return Task::none();
                        };
                        let (dx, dy) = (position.x - last.x, position.y - last.y);
                        if let Some(side) = self.grabbed
                            && dx != 0.0
                        {
                            let panes = self.panes();
                            let width = self.pane_width(side);
                            match side {
                                Side::Left => {
                                    self.state.sidebar =
                                        (width + dx).clamp(layout::SIDEBAR_MIN, panes.sidebar_most);
                                }
                                Side::Right => {
                                    self.state.chat =
                                        (width - dx).clamp(layout::CHAT_MIN, panes.chat_most);
                                }
                            }
                            self.layout_panes();
                        }
                        if self.panning {
                            // Dragging pulls the board along with the hand. The
                            // scroller does not tell the app about a scroll task,
                            // so keep the offset here: a later scroll_to with the
                            // old one would throw the board back.
                            self.board_at.x =
                                (self.board_x() - dx).clamp(0.0, self.board_max_x.get());
                            let (top, bottom, high) = self.board_rows.get();
                            let max_y = (top + bottom - high).max(0.0);
                            self.board_at.y = (self.board_at.y - dy).clamp(0.0, max_y);
                            return iced::widget::operation::scroll_by(
                                BOARD,
                                iced::widget::scrollable::AbsoluteOffset { x: -dx, y: -dy },
                            );
                        }
                    }
                    _ => {}
                }
                Task::none()
            }
            Message::Tab(back) => {
                if back {
                    iced::widget::operation::focus_previous()
                } else {
                    iced::widget::operation::focus_next()
                }
            }
            Message::Help => {
                self.help = !self.help;
                Task::none()
            }
            Message::Palette(msg) => self.palette_update(msg),
            Message::Shortcut(shortcut) => {
                use shortcuts::Shortcut;
                if shortcut == Shortcut::Help {
                    return self.update(Message::Help);
                }
                // The chat search, when the chat is on screen and nothing
                // covers it.
                if shortcut == Shortcut::Find {
                    let covered = self.help
                        || self.palette.open
                        || self.popup.is_some()
                        || self.agent_popup.is_some()
                        || self.moving.is_some()
                        || self.settings.is_some()
                        || self.form.is_some();
                    if covered || !self.chat_shown() || self.state.old_chat {
                        return Task::none();
                    }
                    return self.update(Message::Chat(ui::chat::Event::Find(ui::chat::Find::Open)));
                }
                // The palette and Ctrl+J work over a card or team popup (they
                // replace it), but never throw typed work away.
                if shortcut.anywhere() && !self.help && !self.unsaved() {
                    return match shortcut {
                        Shortcut::Palette => self.toggle_palette(),
                        _ => self.next_needing(),
                    };
                }
                // Under a popup nothing else answers, and typed work is never
                // thrown away by a key.
                if self.help
                    || self.palette.open
                    || self.popup.is_some()
                    || self.agent_popup.is_some()
                    || self.unsaved()
                    || shortcut.anywhere()
                {
                    return Task::none();
                }
                match shortcut {
                    Shortcut::NewProject => self.update(Message::NewProject),
                    Shortcut::Settings if self.settings.is_some() => {
                        self.update(Message::CloseSettings)
                    }
                    Shortcut::Settings => self.update(Message::OpenSettings),
                    Shortcut::Boards | Shortcut::Plan if self.project().is_none() => Task::none(),
                    Shortcut::Boards | Shortcut::Plan => {
                        self.settings = None;
                        self.form = None;
                        let page = if shortcut == Shortcut::Boards {
                            Page::Board
                        } else {
                            Page::Plan
                        };
                        self.update(Message::ShowPage(page))
                    }
                    Shortcut::Help | Shortcut::Palette | Shortcut::Next | Shortcut::Find => {
                        Task::none()
                    }
                }
            }
            Message::Escape => {
                if self.help {
                    self.help = false;
                } else if self.palette.open {
                    return self.palette_update(palette::Msg::Close);
                } else if self.agent_popup.is_some() {
                    self.agent_popup = None;
                } else if self.popup.is_some() {
                    // Escape backs out of the question before closing the card.
                    if self.remove_ask.is_none() && self.cancel_ask.is_none() {
                        return self.update(Message::ClosePopup);
                    }
                    self.remove_ask = None;
                    self.cancel_ask = None;
                } else if self.moving.is_some() {
                    self.moving = None;
                    return focus::composer();
                } else if self.settings.is_some() {
                    self.settings = None;
                } else if self.chat_rows.search.open {
                    return self
                        .update(Message::Chat(ui::chat::Event::Find(ui::chat::Find::Close)));
                } else if self.page == Page::Plan && self.plan_view.selected.is_some() {
                    self.plan_view.selected = None;
                } else if let Some(id) = self.stoppable() {
                    // One Escape is easily meant for something else (leaving
                    // the box, closing an input method), so it takes two.
                    if self.stop_armed(id) {
                        self.escaped = None;
                        return self.update(Message::Stop(id));
                    }
                    self.escaped = Some((id, Instant::now()));
                }
                Task::none()
            }
            Message::OpenLink(card, url) => {
                // The address is read from the saved card and checked again;
                // only a click gets here.
                let command = self
                    .project()
                    .and_then(|p| link_click_command(p, card, &url));
                if let Some(mut command) = command
                    && command.spawn().is_err()
                {
                    self.notice = Some("Could not open the browser.".to_owned());
                }
                Task::none()
            }
            Message::Open(url) => {
                // Only pages on GitHub are ever opened, and the address is
                // built by the app, never taken from an agent.
                if url.starts_with("https://github.com/") && github_command(&url).spawn().is_err() {
                    self.notice = Some("Could not open the browser.".to_owned());
                }
                Task::none()
            }
            Message::ChatWith(id) => {
                self.remove_ask = None;
                self.cancel_ask = None;
                self.popup = None;
                self.selected = Some(id);
                self.show_chat();
                Task::none()
            }
            Message::OpenSettings => {
                self.form = None;
                self.settings = self.project().map(|project| Settings {
                    name: project.name.clone(),
                    chief: project.chief_spec.label(),
                    workers: project
                        .worker_specs
                        .iter()
                        .map(ModelSpec::label)
                        .collect::<Vec<_>>()
                        .join(", "),
                    error: None,
                    saved: None,
                    repo_names: BTreeMap::new(),
                    confirm_delete: false,
                    column_names: BTreeMap::new(),
                    seed_typed: BTreeMap::new(),
                    confirm_reset: false,
                    // The demo has no folders to count: it shows a sample.
                    build_bytes: self.demo.then_some(Some(demo::BUILD_BYTES)),
                    confirm_free: false,
                    free_note: String::new(),
                    page: 0,
                    seed_consent: None,
                    seed_info: Vec::new(),
                    brief: BriefTyped::default(),
                });
                self.count_build_folders()
            }
            Message::CloseSettings => {
                self.settings = None;
                Task::none()
            }
            Message::SetName(value) => self.edit_settings(|s| s.name = value),
            Message::SetRepoName(repo, value) => {
                let path = self.repo_path(repo);
                self.edit_settings(|s| {
                    if let Some(path) = path {
                        s.repo_names.insert(path, value);
                    }
                })
            }
            Message::SaveRepoName(repo) => {
                self.save_repo_name(repo);
                Task::none()
            }
            Message::SettingsPage(page) => {
                if let Some(settings) = &mut self.settings {
                    if settings.page != page {
                        settings.confirm_free = false;
                    }
                    settings.page = page;
                    settings.saved = None;
                }
                Task::none()
            }
            Message::PickChief(spec) => {
                if let Some(settings) = &mut self.settings {
                    settings.chief = spec;
                }
                self.save_settings(Saved::Chief);
                Task::none()
            }
            Message::ReviewerModel(spec) => {
                // Only a worker model, or Automatic; anything else is Automatic.
                let task = self.edit_project(|p| {
                    p.reviewer_spec = ModelSpec::parse(&spec)
                        .filter(|s| p.worker_specs.iter().any(|w| w.same_model(s)));
                });
                if let Some(settings) = &mut self.settings {
                    settings.saved = Some(Saved::Reviewer);
                }
                task
            }
            Message::ToggleWorker(spec) => {
                if let Some(settings) = &mut self.settings {
                    let mut picked: Vec<String> = settings
                        .workers
                        .split(',')
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect();
                    let before = picked.clone();
                    model::toggle_model(&mut picked, spec);
                    // The team always keeps at least one worker model.
                    if picked.is_empty() {
                        picked = before;
                    }
                    settings.workers = picked.join(", ");
                }
                self.save_settings(Saved::Workers);
                Task::none()
            }
            Message::SaveSettings => {
                self.save_settings(Saved::Name);
                Task::none()
            }
            Message::BriefGoal(value) => self.edit_settings(|s| s.brief.goal = Some(value)),
            Message::BriefDecision(at, value) => {
                let project = self
                    .state
                    .current
                    .and_then(|pi| self.state.projects.get(pi));
                if let Some(settings) = &mut self.settings
                    && let Some(line) = settings.brief.lines(project).get_mut(at)
                {
                    *line = value;
                }
                self.edit_settings(|_| {})
            }
            Message::BriefRemove(at) => {
                let project = self
                    .state
                    .current
                    .and_then(|pi| self.state.projects.get(pi));
                if let Some(settings) = &mut self.settings {
                    let lines = settings.brief.lines(project);
                    if at < lines.len() {
                        lines.remove(at);
                    }
                }
                self.edit_settings(|_| {})
            }
            Message::SaveGoal => {
                self.save_brief(Saved::Goal);
                Task::none()
            }
            Message::SaveDecisions => {
                self.save_brief(Saved::Decisions);
                Task::none()
            }
            Message::ApproveMcp(folder, hash) => {
                self.mcp_asks.remove(&folder);
                let repos = self.state.projects.iter_mut().flat_map(|p| &mut p.repos);
                for repo in repos.filter(|r| r.path == folder) {
                    repo.mcp_approved = Some(hash.clone());
                }
                self.save();
                Task::none()
            }
            Message::ApproveClaude(folder, files) => {
                self.claude_asks.remove(&folder);
                let repos = self.state.projects.iter_mut().flat_map(|p| &mut p.repos);
                for repo in repos.filter(|r| r.path == folder) {
                    repo.claude_approved = files.clone();
                }
                self.save();
                Task::none()
            }
            Message::ShowMcp(hash) => {
                self.mcp_shown.insert(hash);
                Task::none()
            }
            Message::ToggleAccess => self.edit_project(|p| p.full_access = !p.full_access),
            Message::ToggleProjectTools => {
                self.mcp_asks.clear();
                self.claude_asks.clear();
                self.edit_project(|p| p.sugento_tools_only = !p.sugento_tools_only)
            }
            Message::ToggleLiveSession => {
                // The process is fixed at its start: a change closes the ones open.
                for live in std::mem::take(&mut self.lives).into_values() {
                    live.close();
                }
                self.live_off.clear();
                self.edit_project(|p| p.live_session = !p.live_session)
            }
            Message::AlreadyChosen => Task::none(),
            Message::SetMode(mode) => self.edit_project(|p| prompts::set_mode(p, mode)),
            Message::Parallel(step) => self.edit_project(|p| {
                p.max_running = (p.max_running as i32 + step).clamp(1, 30) as usize;
            }),
            Message::RepoWorkers(index, step) => self.edit_project(|p| {
                if let Some(repo) = p.repos.get_mut(index) {
                    repo.max_workers = workers_step(repo.max_workers, step);
                }
            }),
            Message::RepoWorkersAuto(index) => self.edit_project(|p| {
                if let Some(repo) = p.repos.get_mut(index) {
                    repo.max_workers = 0;
                }
            }),
            Message::RepoSeedWorkers(index) => self.edit_project(|p| {
                if let Some(repo) = p.repos.get_mut(index) {
                    repo.seed_from_workers = !repo.seed_from_workers;
                }
            }),
            Message::RepoManagedSeed(index) => {
                let on = self
                    .project()
                    .and_then(|p| p.repos.get(index))
                    .is_some_and(|r| r.managed_seed);
                if !on {
                    // Nothing runs until the box is accepted. The text looks
                    // at the disk, so it is made on a thread of its own.
                    let Some(path) = self.repo_path(index) else {
                        return Task::none();
                    };
                    let Some(root) = managed_seed::root() else {
                        return Task::none();
                    };
                    return Task::perform(
                        async move {
                            tokio::task::spawn_blocking(move || {
                                managed_seed::consent(&path, &root).map(|c| c.text())
                            })
                            .await
                            .ok()
                            .flatten()
                        },
                        move |text| Message::SeedConsent(index, text),
                    );
                }
                let path = self.repo_path(index);
                let task = self.edit_project(|p| {
                    if let Some(repo) = p.repos.get_mut(index) {
                        repo.managed_seed = false;
                    }
                });
                if let Some(path) = path {
                    // Stops a running build first; it can never put the seed back.
                    // Another project may hold the same repo with the switch on.
                    let id = managed_seed::repo_id(&path);
                    let on_elsewhere = self
                        .state
                        .projects
                        .iter()
                        .flat_map(|p| &p.repos)
                        .any(|r| r.managed_seed && managed_seed::repo_id(&r.path) == id);
                    managed_seed::turn_off(&path, managed_seed::root(), on_elsewhere);
                }
                Task::batch([task, self.seed_info_task()])
            }
            Message::SeedConsent(index, text) => {
                if let (Some(settings), Some(text)) = (&mut self.settings, text) {
                    settings.seed_consent = Some((index, text));
                }
                Task::none()
            }
            Message::SeedInfoRead(info) => {
                if let Some(settings) = &mut self.settings {
                    settings.seed_info = info;
                }
                Task::none()
            }
            Message::ManagedSeedCancel => {
                if let Some(settings) = &mut self.settings {
                    settings.seed_consent = None;
                }
                Task::none()
            }
            Message::ManagedSeedAllow(index) => {
                if let Some(settings) = &mut self.settings {
                    settings.seed_consent = None;
                }
                let found = self.project().and_then(|p| {
                    let workers = p.cards.iter().map(|c| c.worktree.clone()).collect();
                    p.repos.get(index).map(|r| (r.path.clone(), workers))
                });
                let task = self.edit_project(|p| {
                    if let Some(repo) = p.repos.get_mut(index) {
                        repo.managed_seed = true;
                    }
                });
                if let Some((path, workers)) = found {
                    managed_seed::set_allowed(&path, true);
                    managed_seed::kick(path, workers);
                }
                Task::batch([task, self.seed_info_task()])
            }
            Message::SeedFolderTyped(index, text) => {
                if let Some(settings) = &mut self.settings {
                    settings.error = None;
                    settings.seed_typed.insert(index, text);
                }
                Task::none()
            }
            Message::SeedFolderAdd(index) => {
                let typed = self
                    .settings
                    .as_ref()
                    .and_then(|s| s.seed_typed.get(&index).cloned())
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                let repo_path = self.repo_path(index).unwrap_or_default();
                // The same text check the copy itself makes: no absolute
                // path, no `..`. (Git-ignored is checked when a copy starts.)
                match seed::validate(&repo_path, &typed) {
                    Ok(clean) => {
                        let clean = clean.to_string_lossy().replace('\\', "/");
                        if let Some(settings) = &mut self.settings {
                            settings.error = None;
                            settings.seed_typed.remove(&index);
                        }
                        self.edit_project(|p| {
                            if let Some(repo) = p.repos.get_mut(index)
                                && !repo.seed_folders.contains(&clean)
                            {
                                repo.seed_folders.push(clean);
                            }
                        })
                    }
                    Err(why) => {
                        if let Some(settings) = &mut self.settings {
                            settings.error = Some(why);
                        }
                        Task::none()
                    }
                }
            }
            Message::SeedFolderRemove(index, at) => self.edit_project(|p| {
                if let Some(repo) = p.repos.get_mut(index)
                    && at < repo.seed_folders.len()
                {
                    repo.seed_folders.remove(at);
                }
            }),
            Message::RepoSeed(index) => self.edit_project(|p| {
                if let Some(repo) = p.repos.get_mut(index) {
                    repo.seed_off = !repo.seed_off;
                }
            }),
            Message::FixTries(step) => self.edit_project(|p| {
                p.max_fix = (p.max_fix as i32 + step).clamp(0, 10) as u32;
            }),
            Message::ReportEvery(step) => self.edit_project(|p| {
                p.report_minutes = (i64::from(p.report_minutes.min(240)) + i64::from(step) * 5)
                    .clamp(0, 240) as u32;
            }),
            Message::ChiefCheck(step) => self.edit_project(|p| {
                p.chief_check_minutes = (p.chief_check_minutes as i32 + step).clamp(0, 120) as u32;
            }),
            Message::LeadCheck(step) => self.edit_project(|p| {
                p.lead_check_minutes = (p.lead_check_minutes as i32 + step).clamp(0, 120) as u32;
            }),
            Message::QuietMinutes(step) => self.edit_project(|p| {
                p.quiet_minutes = (p.quiet_minutes as i32 + step)
                    .clamp(resume::MIN_QUIET as i32, resume::MAX_QUIET as i32)
                    as u32;
            }),
            Message::HeartbeatIssues(pi, id, found, issues) => {
                self.heartbeat_issues(pi, id, found, issues)
            }
            Message::LaneTitle(column, title) => self.edit_settings(|s| {
                s.column_names
                    .insert(column, title.chars().take(24).collect());
            }),
            Message::LaneRename(column) => {
                self.rename_column_by_hand(column);
                Task::none()
            }
            Message::LaneMove(index, step) => {
                self.edit_columns(|p| column_actions::move_by_hand(p, index, step))
            }
            Message::LaneToggle(index) => {
                self.edit_columns(|p| column_actions::toggle_by_hand(p, index))
            }
            Message::LaneRemove(index) => {
                let mut why = None;
                let task = self.edit_columns(|p| {
                    why = column_actions::remove_at(p, index).err();
                });
                if let Some(why) = why {
                    self.refused = true;
                    self.notice = Some(format!("Not removed: {why}"));
                }
                task
            }
            Message::LaneAdd(kind) => {
                let mut why = None;
                let task = self.edit_columns(|p| {
                    why = column_actions::add_by_hand(p, kind).err();
                });
                if let Some(why) = why {
                    self.refused = true;
                    self.notice = Some(format!("Not added: {why}"));
                }
                task
            }
            Message::SetProfile(profile) => {
                self.state.profile = Some(profile);
                for project in &mut self.state.projects {
                    project.profile = profile;
                }
                self.save();
                Task::none()
            }
            // The first press only asks: names and meanings are lost.
            Message::LanesReset => {
                if let Some(settings) = &mut self.settings
                    && !std::mem::replace(&mut settings.confirm_reset, true)
                {
                    return Task::none();
                }
                if let Some(settings) = &mut self.settings {
                    settings.confirm_reset = false;
                    settings.column_names.clear();
                }
                self.edit_columns(column_actions::reset)
            }
            Message::Zoom(step) => {
                let percent = (self.state.scale * 100.0).round() as i32 + step * 10;
                self.state.scale = percent.clamp(50, 200) as f32 / 100.0;
                self.peek = [false, false];
                self.layout_panes();
                self.save();
                Task::none()
            }
            Message::AddRepo => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .set_title("Pick a repo folder")
                        .pick_folder()
                        .await
                        .map(|folder| folder.path().to_path_buf())
                },
                Message::RepoAdded,
            ),
            Message::RepoAdded(path) => match path {
                Some(path) => self.add_repo(path),
                None => Task::none(),
            },
            Message::ChangeFolder(repo) => self.pick_folder_for(repo),
            Message::UndoRepo(lead) => self.undo_repo(lead),
            Message::HalfMade(found) => {
                let changed = adopt_recovered(&mut self.state, found);
                if changed.is_empty() {
                    return Task::none();
                }
                self.save();
                Task::batch(changed.into_iter().map(|pi| self.after_change(pi)))
            }
            Message::UndoAfter(key, lead) => {
                // The project may have been deleted meanwhile.
                let Some(pi) = self.state.projects.iter().position(|p| p.key == key) else {
                    return Task::none();
                };
                // The user may have gone to another project meanwhile.
                let shown = std::mem::replace(&mut self.state.current, Some(pi));
                let task = self.undo_repo(lead);
                self.state.current = shown;
                task
            }
            Message::FolderChanged(pi, repo, path) => {
                if let Some(path) = path {
                    self.change_folder(pi, repo, path);
                }
                Task::none()
            }
            Message::DeleteProject => {
                self.delete_project();
                Task::none()
            }
            Message::StripMore => {
                self.strip.open = !self.strip.open;
                Task::none()
            }
            Message::OpenQuestion(index, id) => {
                let Some(project) = self.state.projects.get(index) else {
                    return Task::none();
                };
                let Some(agent) = project.agent(id) else {
                    return Task::none();
                };
                let Some((entry, _)) = question::pending(agent) else {
                    return Task::none();
                };
                let key = ui::chat::Key::Entry(entry.id);
                let thread = (agent.role == Role::Chief).then(|| project.home(entry.thread));
                if self.state.current != Some(index)
                    || self.form.is_some()
                    || self.settings.is_some()
                {
                    let _ = self.apply(Message::SelectProject(index));
                }
                let _ = self.apply(Message::SelectAgent(id));
                if let Some(thread) = thread {
                    let _ = self.apply(Message::OpenThread(thread));
                }
                if self.state.old_chat {
                    return Task::none();
                }
                ui::chat::update(self, ui::chat::Event::Jump(key))
            }
            Message::SelectRepo(index, repo) => {
                let _ = self.update(Message::SelectProject(index));
                if self.state.current == Some(index) {
                    self.focus = Some(repo);
                }
                Task::none()
            }
            Message::SelectProject(index) => {
                if index < self.state.projects.len() {
                    if self.state.current != Some(index) {
                        self.tree_open = true;
                        self.page = Page::Board;
                    }
                    self.state.current = Some(index);
                    self.form = None;
                    self.settings = None;
                    self.focus = None;
                    self.popup = None;
                    self.selected = self.project().and_then(Project::chief).map(|a| a.id);
                    self.save();
                }
                Task::none()
            }
            Message::NewProject => {
                self.settings = None;
                self.form = Some(Form::default());
                self.fit_models();
                Task::none()
            }
            Message::FormStep(step) => {
                self.form_step(step);
                Task::none()
            }
            Message::FormToggleWorker(spec) => self.edit_form(|form| {
                let mut picked: Vec<String> = form
                    .workers
                    .split(',')
                    .map(|w| w.trim().to_owned())
                    .filter(|w| !w.is_empty())
                    .collect();
                model::toggle_model(&mut picked, spec);
                form.workers = picked.join(", ");
                form.touched = true;
            }),
            Message::FormFirst(value) => self.edit_form(|form| form.first = value),
            Message::FormCreateStart => {
                let Some(form) = &self.form else {
                    return Task::none();
                };
                let first = form.first_task().to_owned();
                let looking = self.create_project();
                if self.form.is_none()
                    && let Some(id) = self.selected
                {
                    // Setup sends only its own task, never another chat's draft or attachments.
                    let start = self.answer_in(id, &first, Some(model::Thread::General));
                    return Task::batch([looking, start]);
                }
                looking
            }
            Message::CheckTools => {
                if self
                    .tools
                    .iter()
                    .any(|tool| tool.state == setup::ToolState::Checking)
                {
                    return Task::none();
                }
                for tool in &mut self.tools {
                    tool.state = setup::ToolState::Checking;
                }
                Task::perform(setup::check_all(), Message::ToolsChecked)
            }
            Message::OriginsLooked(found) => {
                if self.origins_known(found) {
                    // The first sight is kept even if the app closes before any other save.
                    self.save();
                }
                Task::none()
            }
            Message::ToolsChecked(found) => {
                for (key, state) in found {
                    if let Some(tool) = self.tools.iter_mut().find(|t| t.key == key) {
                        tool.state = state;
                    }
                }
                self.fit_models();
                Task::none()
            }
            Message::StartDemo => {
                self.saved = Some(std::mem::replace(&mut self.state, demo::state()));
                self.demo = true;
                self.reset_screen();
                Task::none()
            }
            Message::DismissLockNotice => {
                self.lock_notice = None;
                Task::none()
            }
            Message::ExitDemo => {
                self.state = self.saved.take().unwrap_or_else(|| {
                    let mut state = store::load();
                    metrics::loaded(&mut state.projects);
                    state
                });
                self.demo = false;
                end_leftovers(&self.state.projects);
                self.reset_screen();
                Task::perform(setup::check_all(), Message::ToolsChecked)
            }
            Message::FormName(value) => self.edit_form(|form| form.name = value),
            Message::FormRepo(index, value) => self.edit_repos(|form| {
                if let Some(slot) = form.repos.get_mut(index) {
                    *slot = value;
                }
            }),
            Message::FormAddRepo => self.edit_repos(|form| form.repos.push(String::new())),
            Message::FormRemoveRepo(index) => self.edit_repos(|form| {
                if form.repos.len() > 1 && index < form.repos.len() {
                    form.repos.remove(index);
                }
            }),
            Message::FormBrowse(index) => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .set_title("Pick a repo folder")
                        .pick_folder()
                        .await
                        .map(|folder| folder.path().to_path_buf())
                },
                move |path| Message::FormBrowsed(index, path),
            ),
            Message::FormBrowsed(index, path) => self.edit_repos(|form| {
                if let (Some(path), Some(slot)) = (path, form.repos.get_mut(index)) {
                    *slot = path.display().to_string();
                    // Save the user a step: name the project after its first folder.
                    if form.name.trim().is_empty()
                        && let Some(folder) = path.file_name()
                    {
                        form.name = folder.to_string_lossy().into_owned();
                    }
                }
            }),
            Message::FormRecheck => self.edit_repos(|_| {}),
            Message::FormChecked(id, checks) => {
                if let Some(form) = &mut self.form
                    && form.pending_check == Some(id)
                {
                    form.checks = checks;
                    form.pending_check = None;
                }
                Task::none()
            }
            Message::FormShowModels => self.edit_form(|form| form.show_models = true),
            Message::FormChief(value) => self.edit_form(|form| {
                form.chief = value;
                form.touched = true;
            }),
            Message::FormToggleAccess => {
                self.edit_form(|form| form.full_access = !form.full_access)
            }
            Message::FormCancel => {
                self.form = None;
                Task::none()
            }
            Message::FormCreate => self.create_project(),
            Message::SelectAgent(id) | Message::ShowLead(id, ..) => {
                self.selected = Some(id);
                self.show_chat();
                let Message::ShowLead(_, repo, width) = message else {
                    return Task::none();
                };
                if let Some(x) = ui::lead_target(self, repo, width) {
                    self.board_at.x = x;
                } else {
                    // A different repo is focused, or this lead is beyond
                    // the first three boards. Show its own board at home.
                    self.focus = Some(repo);
                    self.board_at = self.home();
                }
                iced::widget::operation::scroll_to(BOARD, self.board_at)
            }
            Message::ArchivedThreads => {
                self.archived_open = !self.archived_open;
                Task::none()
            }
            Message::OpenThread(thread) => {
                let before = std::mem::replace(&mut self.thread, thread);
                self.thread_project = self.project().map_or(0, |p| p.key);
                let current = self.state.current;
                if let Some(project) = current.and_then(|at| self.state.projects.get_mut(at)) {
                    project.mark_read(before);
                    project.mark_read(thread);
                }
                Task::none()
            }
            Message::TalkAboutCard(card) => {
                // The card may have finished since the popup was drawn.
                let Some(project) = self.project() else {
                    return Task::none();
                };
                if !project
                    .cards
                    .iter()
                    .any(|c| c.id == card && c.can_talk_about())
                {
                    return Task::none();
                }
                let Some(chief) = project.chief().map(|a| a.id) else {
                    return Task::none();
                };
                let _ = self.apply(Message::ChatWith(chief));
                let _ = self.apply(Message::OpenThread(model::Thread::Card(card)));
                focus::composer()
            }
            Message::MovePick(entry) => {
                self.moving = entry.map(ui::threads::Picker::new);
                if self.moving.is_some() {
                    return iced::widget::operation::focus(ui::threads::PICK_ID);
                }
                focus::composer()
            }
            Message::MoveSearch(query) => {
                if let Some(pick) = &mut self.moving {
                    pick.search(query);
                }
                Task::none()
            }
            Message::MoveStep(by) => {
                let count = self.move_choices().len();
                if let Some(pick) = &mut self.moving {
                    pick.step(by, count);
                }
                Task::none()
            }
            Message::MoveHover(at) => {
                if let Some(pick) = &mut self.moving {
                    // Only rendered rows emit hover. Avoid ranking the whole board again.
                    pick.picked = at;
                }
                Task::none()
            }
            Message::MoveChoose => {
                let found = self.move_choices();
                let chosen = self.moving.as_ref().and_then(|pick| {
                    let card = pick.chosen(&found)?;
                    Some(Message::MoveTalk(pick.entry, card.id))
                });
                match chosen {
                    Some(step) => self.update(step),
                    None => Task::none(),
                }
            }
            Message::MoveTalk(entry, card) => {
                if self.moving.as_ref().map(|pick| pick.entry) != Some(entry) {
                    return Task::none();
                }
                self.moving = None;
                let chief = self.selected;
                let current = self.state.current;
                let project = current.and_then(|at| self.state.projects.get_mut(at));
                if let (Some(project), Some(chief)) = (project, chief) {
                    match project.move_talk(chief, entry, card) {
                        Ok(()) => self.save(),
                        Err(why) => self.notice = Some(why),
                    }
                }
                focus::composer()
            }
            Message::Input(value) => {
                self.editor = iced::widget::text_editor::Content::with_text(&value);
                self.editor.perform(iced::widget::text_editor::Action::Move(
                    iced::widget::text_editor::Motion::DocumentEnd,
                ));
                self.input = value;
                Task::none()
            }
            Message::Edit(action) => {
                self.editor.perform(action);
                self.input = self.editor.text().trim_end_matches('\n').to_owned();
                Task::none()
            }
            Message::Recall(older) => {
                let step = self
                    .state
                    .current
                    .and_then(|index| self.state.projects.get(index))
                    .zip(self.selected)
                    .and_then(|(project, id)| project.agent(id))
                    .and_then(|agent| ui::chat::recall(self, agent, older));
                let Some((words, walk)) = step else {
                    return Task::none();
                };
                let key = self.draft_key();
                let task = self.update(Message::Input(words));
                // Input is not typing: the walk goes on from what it gave.
                self.walk = key.zip(walk);
                task
            }
            Message::PasteKey => {
                // Reading a big screenshot and saving its PNG takes a while:
                // a thread of its own does it, and the box says so meanwhile.
                // The demo never writes to the data folder.
                let folder = store::folder()
                    .filter(|_| !self.demo)
                    .map(|folder| folder.join("images"));
                self.adding_images += 1;
                // The chat it was pasted in, for when the user moves on.
                let key = self.draft_key();
                Task::perform(paste::read_in_background(folder), move |result| {
                    Message::ImagePasted(key, result)
                })
            }
            Message::ImagePasted(key, result) => {
                self.adding_images = self.adding_images.saturating_sub(1);
                match result {
                    Ok(Some(image)) => self.paste_image_into(key, image),
                    // Text goes in the box on screen only if it is the same
                    // chat; it is still on the clipboard otherwise.
                    Ok(None) if key == self.draft_key() => {
                        iced::clipboard::read().map(Message::PasteText)
                    }
                    Ok(None) => Task::none(),
                    Err(error) => {
                        self.notice = Some(error);
                        Task::none()
                    }
                }
            }
            Message::PasteText(Some(text)) => {
                use iced::widget::text_editor::{Action, Edit};
                let edit = self.update(Message::Edit(Action::Edit(Edit::Paste(text.into()))));
                Task::batch([focus::composer(), edit])
            }
            Message::PasteText(None) => Task::none(),
            Message::OpenImage(path) => {
                let path = PathBuf::from(path);
                let saved = store::folder()
                    .is_some_and(|folder| paste::is_saved_image(&path, &folder.join("images")));
                if !saved || !path.is_file() {
                    self.notice = Some("That image is not on this computer any more.".to_owned());
                } else {
                    let mut shell = std::process::Command::new(if cfg!(windows) {
                        "explorer"
                    } else if cfg!(target_os = "macos") {
                        "open"
                    } else {
                        "xdg-open"
                    });
                    if shell.arg(&path).spawn().is_err() {
                        self.notice = Some("Could not open the image.".to_owned());
                    }
                }
                Task::none()
            }
            Message::QuoteWords(words) => {
                // The selection it may have come from has done its job.
                self.chat_rows.texts.deselect();
                self.quote = self.here().map(|(project, agent, thread)| Quoted {
                    project,
                    agent,
                    thread,
                    words,
                    reply: None,
                });
                // Adding or removing the chip moves the editor in the widget tree.
                focus::composer()
            }
            Message::RemoveQuote => {
                self.quote = None;
                focus::composer()
            }
            Message::QuoteReply => {
                let Some((project, agent, thread)) = self.here() else {
                    return Task::none();
                };
                let filter = self.chat_rows.filter_of(agent);
                let replies = self.replies_here();
                // Identical replies are still different entries. If the entry
                // disappeared or the conversation changed, start at the newest.
                let earlier = self.quote.as_ref().and_then(|quote| {
                    let (id, chip) = quote.reply.as_ref()?;
                    if (quote.project, quote.agent, quote.thread) != (project, agent, thread)
                        || chip != filter
                    {
                        return None;
                    }
                    let at = replies.iter().position(|(entry, _)| entry == id)?;
                    replies[..at].last()
                });
                let Some(&(id, words)) = earlier.or(replies.last()) else {
                    return Task::none();
                };
                self.quote = Some(Quoted {
                    project,
                    agent,
                    thread,
                    words: words.to_owned(),
                    reply: Some((id, filter.clone())),
                });
                self.chat_rows.texts.deselect();
                focus::composer()
            }
            Message::RemoveImage(index) => {
                if index < self.images.len() {
                    let image = self.images.remove(index);
                    discard_unsent(std::slice::from_ref(&image));
                }
                Task::none()
            }
            Message::ToggleSteps(agent, at) => {
                ui::chat::hold(self, at);
                if !self.steps_open.remove(&(agent, at)) {
                    self.steps_open.insert((agent, at));
                }
                Task::none()
            }
            Message::ChatScrolled(from_end, height) => {
                self.chat_rows.scrolled(from_end, height);
                Task::none()
            }
            Message::ChatMeasured(agent, key, height) => {
                self.chat_rows.measured(agent, key, height);
                ui::chat::follow(self)
            }
            Message::Chat(event) => ui::chat::update(self, event),
            Message::Send => Task::batch([focus::composer(), self.send()]),
            Message::Hold => Task::batch([focus::composer(), self.hold()]),
            Message::Held(id, held, act) => self.held(id, held, act),
            Message::Answer(id, text) => self.answer(id, &text),
            Message::Choose(id, question, button) => self.choose(id, question, button),
            Message::Retry(id) => self.retry(id),
            Message::RetryAnswer(id, answer) => self.retry_answer(id, answer),
            Message::EditSent(id, entry) => self.edit_sent(id, entry),
            Message::Folders(seen) => self.on_folders(seen),
            Message::Stop(id) => {
                let Some(pi) = self.state.current else {
                    return Task::none();
                };
                self.stop_by_user(pi, id);
                self.after_change(pi)
            }
            Message::Interrupt(id) => {
                let Some(pi) = self.state.current else {
                    return Task::none();
                };
                self.interrupt_by_user(pi, id);
                self.after_change(pi)
            }
            Message::Run(pi, id, turn, event) => self.on_run(pi, id, turn, event),
            Message::TurnBegan(pi, id, number, start) => {
                // A turn that is over, or not the one running now, is too late.
                let running = self
                    .turns
                    .get(&(pi, id))
                    .is_some_and(|t| t.number == number);
                match start {
                    Some(start) if running => {
                        self.turn_starts.insert((pi, id), (number, start));
                    }
                    _ => {}
                }
                Task::none()
            }
            Message::TurnChanged(pi, id, thread, Some(changes)) => {
                let Some(agent) = self
                    .state
                    .projects
                    .get_mut(pi)
                    .and_then(|p| p.agent_mut(id))
                else {
                    return Task::none();
                };
                let files = changes.files.len() + changes.more;
                agent.push(
                    Who::System,
                    words::changed_files(files, changes.added, changes.removed),
                );
                if let Some(entry) = agent.transcript.last_mut() {
                    entry.thread = thread;
                    entry.changes = Some(changes);
                }
                self.save();
                Task::none()
            }
            Message::TurnChanged(_, _, _, None) => Task::none(),
            Message::Worktree(pi, card_id, result) => self.on_worktree(pi, card_id, result),
            Message::BaseChecked(pi, repo, base) => self.on_base_checked(pi, repo, base),
            Message::PollGithub => self.poll_all(),
            Message::Prs(pi, repo, Ok(prs)) => {
                self.poll_done(pi, repo);
                self.on_prs(pi, repo, &prs)
            }
            Message::Prs(pi, repo, Err(error)) => {
                self.poll_done(pi, repo);
                self.notice = Some(format!("GitHub: {error}"));
                Task::none()
            }
            Message::Merge(card_id) => self.merge(card_id),
            Message::Review(message) => self.on_review(message),
            Message::Tracker(key, lead, result) => {
                let Some(pi) = self.state.projects.iter().position(|p| p.key == key) else {
                    return Task::none();
                };
                let project = &mut self.state.projects[pi];
                match result {
                    // Nothing new to act on: it waits for the next turn.
                    Ok(done) if !done.wake => agent_note(project, lead, &done.text),
                    Ok(done) => project.deliver(lead, "system", &done.text),
                    Err(why) => project.deliver(lead, "system", &why),
                }
                self.save();
                self.after_change(pi)
            }
            Message::Merged(pi, result) => {
                match result {
                    Ok(()) => self.notice = None,
                    Err(error) => self.notice = Some(format!("Merge failed: {error}")),
                }
                // A merge can close issues, so the saved ones are out of date.
                if let Some(project) = self.state.projects.get(pi) {
                    let repos = project.repos.iter().map(|repo| repo.path.clone());
                    self.plan.mark_stale(repos);
                }
                if self.page == Page::Plan && self.state.current == Some(pi) {
                    return Task::batch([self.load_plan(false), self.poll_project(pi)]);
                }
                self.poll_project(pi)
            }
            Message::Mcp(call) => self.on_call(call),
            Message::ToggleOutside => {
                self.state.outside_access = !self.state.outside_access;
                self.save();
                // Off: the port closes as the server is dropped.
                self.start_outside()
            }
            Message::NewOutsideToken => {
                self.new_outside_token();
                Task::none()
            }
            Message::CopyOutsideToken => {
                let Some(running) = &self.outside else {
                    return Task::none();
                };
                self.notice =
                    Some("Token copied. Clear your clipboard after pasting it.".to_owned());
                iced::clipboard::write(running.token_text())
            }
            Message::Outside(call) => self.on_outside(call),
            Message::Bench(step) => self.bench(step),
            Message::Quit => {
                let _ = EXIT_REASON.set("event loop ended: window close request");
                store::log_exit("clean quit");
                self.save();
                self.halt_all();
                exit_when_ended()
            }
            Message::CancelCard(card_id) => {
                self.remove_ask = None;
                let Some(pi) = self.state.current else {
                    return Task::none();
                };
                if self.cancel_ask != Some(card_id) {
                    self.cancel_ask = Some(card_id);
                    return Task::none();
                }
                self.cancel_ask = None;
                self.popup = None;
                let project = &mut self.state.projects[pi];
                let Some(card) = project.cards.iter().find(|c| c.id == card_id).cloned() else {
                    return Task::none();
                };
                // Stop the worker at once.
                self.halt(pi, card.worker, Halt::User);
                let project = &mut self.state.projects[pi];
                if let Some(worker) = project.agent_mut(card.worker) {
                    worker.busy = false;
                    worker.in_flight = false;
                    worker.inbox.clear();
                    worker.activity.clear();
                    question::cancel(worker);
                    worker.push(Who::System, "Task cancelled by you. Stopped.");
                }
                // The lead checks whether that is safe and reports upward;
                // the orchestrator then tells the user.
                let mut what = format!("The user cancelled the task \"{}\"", card.title);
                if let Some(issue) = card.issue {
                    what.push_str(&format!(" (issue #{issue})"));
                }
                if let Some(pr) = &card.pr {
                    what.push_str(&format!(", pull request #{}", pr.number));
                }
                what.push_str(&format!(
                    ". Its worker was stopped and the branch `{}` is left as it is.                      Do not restart this task. Check if cancelling breaks anything: other tasks                      that depend on it, or half-done changes that were already merged.                      If it is safe, close its issue and pull request with a short comment, then                      message the orchestrator with exactly one line: \"Cancelled: {}\".                      If it is NOT safe, do not close anything and message the orchestrator                      with what breaks and what you suggest. The orchestrator must pass                      your answer on to the user.",
                    card.branch, card.title
                ));
                if let Some(lead) = project.lead_of(card.repo).map(|a| a.id) {
                    project.deliver(lead, "system", &what);
                }
                if let Some(chief) = project.chief().map(|a| a.id) {
                    project.deliver(
                        chief,
                        "system",
                        &format!(
                            "The user cancelled the task \"{}\". Its team lead is checking if that is safe and will report to you. When it does, tell the user in one or two lines: just \"Cancelled\" if all is fine, or what the problem is.",
                            card.title
                        ),
                    );
                }
                self.reviews.abort(pi, card_id);
                queue::cancel(&mut self.state.projects[pi], card_id);
                self.remove_card(pi, card_id);
                // Like a lead's cancel: the folder goes at once, but only a
                // clean, fully pushed one.
                let repo = self.state.projects[pi]
                    .repos
                    .get(card.repo)
                    .map(|repo| repo.path.clone());
                let (seed_off, seed_list) = self.state.projects[pi]
                    .repos
                    .get(card.repo)
                    .map(|r| (r.seed_off, r.seed_folders.clone()))
                    .unwrap_or_default();
                let mut tasks = vec![self.after_change(pi)];
                if let Some(repo) = repo.filter(|_| !self.demo) {
                    let tidy = Tidy {
                        repo,
                        worktree: card.worktree.clone(),
                        branch: card.branch.clone(),
                        title: card.title.clone(),
                        why: TidyWhy::UserCancel,
                        pr: None,
                        seed_running: false,
                        seed_off,
                        seed_list,
                    };
                    tasks.push(self.start_tidy(pi, card.worker, card_id, tidy));
                }
                Task::batch(tasks)
            }
            Message::AskRemove(card) => {
                self.cancel_ask = None;
                self.remove_ask = card.filter(|id| self.popup.is_some_and(|(open, _)| open == *id));
                Task::none()
            }
            Message::DismissCard(card_id) => {
                // Consume one confirmation before even starting the folder
                // check. A queued second click must not start another check.
                if self.remove_ask != Some(card_id)
                    || !self.popup.is_some_and(|(open, _)| open == card_id)
                {
                    return Task::none();
                }
                self.remove_ask = None;
                self.popup = None;
                let Some(pi) = self.state.current else {
                    return Task::none();
                };
                // With work only its folder has, the user is warned first.
                let project = &self.state.projects[pi];
                let unwarned = project
                    .cards
                    .iter()
                    .find(|c| c.id == card_id && c.worktree.exists())
                    .filter(|c| project.agent(c.worker).is_some_and(|a| !a.remove_warned));
                if !self.demo
                    && let Some(card) = unwarned
                {
                    let (folder, branch) = (card.worktree.clone(), card.branch.clone());
                    let others = other_branches(project, card);
                    let prs: Vec<PrInfo> = card.pr.iter().cloned().collect();
                    let look = move || keep::look(&folder, &branch, &others, &prs).0;
                    return Task::perform(tokio::task::spawn_blocking(look), move |work| {
                        let work = work.unwrap_or(keep::Work::Unknown);
                        Message::RemoveChecked(pi, card_id, work != keep::Work::None)
                    });
                }
                self.dismiss(pi, card_id)
            }
            Message::TidyReady(pi, card_id, tidy) => {
                let wanted = self
                    .state
                    .projects
                    .get(pi)
                    .is_some_and(|project| tidy.wanted(project, card_id));
                if !wanted {
                    return Task::none();
                }
                let (title, folder) = (tidy.title.clone(), tidy.worktree.clone());
                // From here until it is done, no reopen may start a worker in it.
                self.tidying.insert(folder.clone());
                let work = tokio::task::spawn_blocking(move || tidy_now(&tidy));
                Task::perform(work, move |done| {
                    let why = done.unwrap_or_else(|_| Some("kept: could not be checked".into()));
                    Message::FolderTidied(pi, card_id, title.clone(), folder.clone(), why)
                })
            }
            Message::FolderTidied(pi, card_id, title, folder, why) => {
                self.tidying.remove(&folder);
                // The folder is gone: a worker that waited for it must make
                // it again (Retry does) before any turn starts in it.
                if why.is_none()
                    && let Some(project) = self.state.projects.get_mut(pi)
                {
                    for agent in project.agents.iter_mut().filter(|a| a.cwd == folder) {
                        agent.ready = false;
                        agent.error =
                            "Its work folder was deleted. Retry starts it again.".to_owned();
                    }
                }
                let Some(project) = self.state.projects.get_mut(pi) else {
                    return Task::none();
                };
                match project.cards.iter_mut().find(|c| c.id == card_id) {
                    Some(card) => {
                        // A removed folder leaves no old "kept" note behind.
                        card.marks.folder = why.clone().unwrap_or_default();
                        if let Some(why) = why {
                            card_tools::record(card, format!("folder {why}"));
                        }
                    }
                    // The card is gone (the user's Cancel): say it here.
                    None => {
                        if let Some(why) = why {
                            self.notice = Some(format!(
                                "The folder of the cancelled task \"{title}\" was left: {why}"
                            ));
                        }
                    }
                }
                self.after_change(pi)
            }
            Message::BuildUsage(bytes) => {
                if let Some(settings) = &mut self.settings {
                    settings.build_bytes = Some(bytes);
                }
                Task::none()
            }
            Message::FreeBuild => {
                if self.freeing {
                    return Task::none();
                }
                let Some(settings) = &mut self.settings else {
                    return Task::none();
                };
                if !std::mem::replace(&mut settings.confirm_free, true) {
                    return Task::none();
                }
                settings.confirm_free = false;
                self.free_build_now()
            }
            Message::BuildFreed(bytes, why, folders) => {
                for folder in &folders {
                    self.tidying.remove(folder);
                }
                self.freeing = false;
                if let Some(settings) = &mut self.settings {
                    let freed = words::disk_space(bytes);
                    settings.free_note = match why {
                        Some(why) => format!("Freed {freed}. Not all: {why}"),
                        None => format!("Freed {freed}."),
                    };
                }
                self.count_build_folders()
            }
            Message::RemoveChecked(pi, card_id, has_work) => {
                if !has_work {
                    return self.dismiss(pi, card_id);
                }
                let Some(project) = self.state.projects.get_mut(pi) else {
                    return Task::none();
                };
                let worker = project.cards.iter().find(|c| c.id == card_id);
                if let Some(agent) = worker
                    .map(|c| c.worker)
                    .and_then(|id| project.agent_mut(id))
                {
                    agent.remove_warned = true;
                    // The card itself shows the warning.
                    self.notice = Some(
                        "That card has unpushed work. Press Remove card again to remove it."
                            .to_owned(),
                    );
                }
                project.refresh_cards();
                Task::none()
            }
            Message::MergedChecked(pi, card_id, found) => self.on_merged(pi, card_id, *found),
        }
    }

    /// Worker folders of ended cards in the open project whose build output
    /// may go now: no turn, no seed copy, no live card shares the folder.
    fn ended_build_folders(&self, pi: usize) -> Vec<Ended> {
        let Some(project) = self.state.projects.get(pi) else {
            return Vec::new();
        };
        let mut found: Vec<Ended> = Vec::new();
        for card in &project.cards {
            let ended = card.merged || card.marks.ended.is_some();
            let busy = project
                .agent(card.worker)
                .is_some_and(|a| a.busy || a.in_flight);
            let shared = project.cards.iter().any(|c| {
                c.id != card.id
                    && c.worktree == card.worktree
                    && !c.merged
                    && c.marks.ended.is_none()
            });
            let Some(repo) = project.repos.get(card.repo) else {
                continue;
            };
            if !ended
                || busy
                || shared
                || self.tidying.contains(&card.worktree)
                || seed::running(&card.worktree)
                || found.iter().any(|f| f.job.1 == card.worktree)
            {
                continue;
            }
            found.push(Ended {
                job: (
                    repo.path.clone(),
                    card.worktree.clone(),
                    repo.seed_off,
                    repo.seed_folders.clone(),
                ),
                worker: card.worker,
                card: card.id,
            });
        }
        found
    }

    /// Counts the build folders of ended workers in the background (not per
    /// redraw). `None` in the message means the count failed.
    fn count_build_folders(&self) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        let list: Vec<BuildJob> = self
            .ended_build_folders(pi)
            .into_iter()
            .map(|e| e.job)
            .collect();
        if self.demo {
            return Task::none();
        }
        if list.is_empty() {
            return Task::done(Message::BuildUsage(Some(0)));
        }
        Task::future(async move {
            let bytes = tokio::task::spawn_blocking(move || build_clean::usage(&list)).await;
            Message::BuildUsage(bytes.ok())
        })
    }

    /// 'Free up': the same checked removal, for ended cards only. The
    /// folders are marked in `tidying` until `BuildFreed`, like the normal
    /// cleanup, so no retry, reopen or new turn starts in them meanwhile.
    fn free_build_now(&mut self) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        if self.demo {
            return Task::none();
        }
        let list = self.ended_build_folders(pi);
        if list.is_empty() {
            if let Some(settings) = &mut self.settings {
                settings.free_note = "Nothing to free.".to_owned();
            }
            return Task::none();
        }
        if let Some(settings) = &mut self.settings {
            settings.free_note = "Freeing…".to_owned();
        }
        self.freeing = true;
        let mut earlier = Vec::new();
        for e in &list {
            self.tidying.insert(e.job.1.clone());
            earlier.extend(self.ending_of(pi, e.worker));
            earlier.extend(self.reviews.ending_of(pi, e.card));
        }
        let folders: Vec<PathBuf> = list.iter().map(|e| e.job.1.clone()).collect();
        let jobs: Vec<BuildJob> = list.into_iter().map(|e| e.job).collect();
        Task::future(async move {
            // A worker that just stopped: its programs end first.
            runner::tree::ended(earlier).await;
            let done = tokio::task::spawn_blocking(move || {
                let (mut freed, mut why) = (0, Vec::new());
                for (repo, tree, off, names) in jobs {
                    let folders = seed::folders_from(&repo, off, &names);
                    // `clean` looks again (seed copy, links, git) before it deletes.
                    match build_clean::clean(&repo, &tree, &folders) {
                        Ok(n) => freed += n,
                        // One stuck folder does not stop the others; say which.
                        Err(e) => why.push(format!(
                            "{}: {e}",
                            tree.file_name().unwrap_or_default().to_string_lossy()
                        )),
                    }
                }
                (freed, (!why.is_empty()).then(|| why.join("; ")))
            })
            .await;
            match done {
                Ok((freed, why)) => Message::BuildFreed(freed, why, folders),
                Err(_) => Message::BuildFreed(0, Some("the check failed".into()), folders),
            }
        })
    }

    fn edit_settings(&mut self, change: impl FnOnce(&mut Settings)) -> Task<Message> {
        if let Some(settings) = &mut self.settings {
            change(settings);
            settings.saved = None;
            settings.confirm_delete = false;
            settings.confirm_reset = false;
        }
        Task::none()
    }

    /// Saves the name typed for a column, or says why it cannot be saved. A
    /// refused name stays in the field.
    fn rename_column_by_hand(&mut self, column: u64) {
        let Some(name) = self
            .settings
            .as_ref()
            .and_then(|s| s.column_names.get(&column).cloned())
        else {
            return;
        };
        let mut why = None;
        let _ = self.edit_columns(|p| {
            let plain = p.profile == model::Profile::NotCoder;
            if let Some(at) = p.columns.iter().position(|c| c.id == column) {
                why = column_actions::rename_by_hand(p, at, &name, plain).err();
            }
        });
        match why {
            Some(why) => self.notice = Some(format!("Not renamed: {why}")),
            None => {
                if let Some(settings) = &mut self.settings {
                    settings.column_names.remove(&column);
                    settings.saved = Some(Saved::Row(Row::Columns));
                }
            }
        }
    }

    /// A change the user makes to the columns: the orchestrator is told.
    fn edit_columns(&mut self, change: impl FnOnce(&mut Project)) -> Task<Message> {
        self.edit_project(|p| {
            let before = p.columns.clone();
            change(p);
            if p.columns != before {
                column_actions::changed_by_user(p);
            }
        })
    }

    /// Reads the app seed lines of the settings page on a thread of its own
    /// (never while drawing, never on the window thread).
    fn seed_info_task(&self) -> Task<Message> {
        let root = managed_seed::root().unwrap_or_default();
        let repos: Vec<(PathBuf, bool)> = self
            .project()
            .map(|p| {
                p.repos
                    .iter()
                    .map(|r| (r.path.clone(), r.managed_seed))
                    .collect()
            })
            .unwrap_or_default();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    repos
                        .iter()
                        .map(|(path, on)| SeedInfo {
                            offered: !managed_seed::commands(path).is_empty(),
                            status: if *on {
                                managed_seed::status_line(path, &root)
                            } else {
                                String::new()
                            },
                        })
                        .collect()
                })
                .await
                .unwrap_or_default()
            },
            Message::SeedInfoRead,
        )
    }

    /// At start: a seed whose repo has the switch off is deleted (a delete
    /// that a crash or a quit cut short). A thread of its own does it.
    fn clean_off_seeds(&self) {
        let Some(root) = managed_seed::root() else {
            return;
        };
        let all: Vec<(PathBuf, bool)> = self
            .state
            .projects
            .iter()
            .flat_map(|p| &p.repos)
            .map(|r| (r.path.clone(), r.managed_seed))
            .collect();
        let off = managed_seed::off_repos(&all);
        std::thread::spawn(move || {
            managed_seed::clean_off(off, &root);
        });
    }

    /// Looks at the app seed of every repo that allowed one. Each look is a
    /// background thread that mostly ends at once (see `managed_seed::due`).
    fn kick_managed_seeds(&self) {
        managed_seed::sync_allowed(
            self.state
                .projects
                .iter()
                .flat_map(|p| &p.repos)
                .filter(|r| r.managed_seed)
                .map(|r| r.path.as_path()),
        );
        for project in &self.state.projects {
            let workers: Vec<PathBuf> = project.cards.iter().map(|c| c.worktree.clone()).collect();
            for repo in project.repos.iter().filter(|r| r.managed_seed) {
                managed_seed::kick(repo.path.clone(), workers.clone());
            }
        }
    }

    /// The board zoom, 10% per step, from 20% to 200%.
    fn step_board_zoom(&mut self, step: i32) {
        let percent = (self.state.board_zoom * 100.0).round() as i32 + step * 10;
        self.state.board_zoom = percent.clamp(20, 200) as f32 / 100.0;
        self.save();
    }

    /// Changes a setting of the current project and saves at once.
    fn edit_project(&mut self, change: impl FnOnce(&mut Project)) -> Task<Message> {
        if let Some(project) = self
            .state
            .current
            .and_then(|pi| self.state.projects.get_mut(pi))
        {
            change(project);
        }
        self.save();
        Task::none()
    }

    /// Applies the name and model fields of the settings page.
    fn save_settings(&mut self, which: Saved) {
        let (Some(pi), Some(settings)) = (self.state.current, &mut self.settings) else {
            return;
        };
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        // Picking a team model must leave a pending project rename alone.
        let name = if which == Saved::Name {
            settings.name.trim()
        } else {
            &project.name
        };
        let chief = ModelSpec::parse(&settings.chief);
        let workers: Vec<ModelSpec> = settings
            .workers
            .split(',')
            .filter_map(ModelSpec::parse)
            .collect();
        let (Some(chief), false, false) = (chief, name.is_empty(), workers.is_empty()) else {
            settings.error = Some(
                "Need a name, an orchestrator model and at least one worker model.".to_owned(),
            );
            return;
        };
        if which == Saved::Name {
            project.name = name.to_owned();
            settings.name.clone_from(&project.name);
        }
        project.worker_specs = workers;
        for agent in &mut project.agents {
            if agent.role == Role::Chief
                || (matches!(agent.role, Role::Lead { .. }) && !agent.lead_override)
            {
                agent.set_spec(chief.clone());
            }
        }
        project.chief_spec = chief;
        settings.error = None;
        settings.saved = Some(which);
        self.save();
    }

    /// Saves the goal or the decisions typed in Settings. The user's edit
    /// wins: every chat is told it on its next turn.
    fn save_brief(&mut self, which: Saved) {
        let (Some(pi), Some(settings)) = (self.state.current, &mut self.settings) else {
            return;
        };
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        if which == Saved::Goal {
            if !settings.brief.goal_dirty(project) {
                return;
            }
            let Some(goal) = settings.brief.goal.take() else {
                return;
            };
            thread_brief::set_goal(project, &goal);
            if let Some(chief) = project.agents.iter_mut().find(|a| a.role == Role::Chief) {
                chief.goal_edited = chief.in_flight;
            }
        } else {
            let Some(draft) = settings.brief.decisions.take() else {
                return;
            };
            if !draft.save(project) {
                return;
            }
        }
        settings.error = None;
        settings.saved = Some(which);
        self.save();
    }

    /// Applies the name typed for one repo. Says why on the page if not.
    fn save_repo_name(&mut self, repo: usize) {
        let Some(path) = self.repo_path(repo) else {
            return;
        };
        let (Some(pi), Some(settings)) = (self.state.current, &mut self.settings) else {
            return;
        };
        let (Some(project), Some(name)) = (
            self.state.projects.get_mut(pi),
            settings.repo_names.get(&path),
        ) else {
            return;
        };
        let result = rename::rename_repo(project, repo, name);
        settings.error = result.clone().err();
        if result.is_ok() {
            if result == Ok(true) {
                settings.saved = Some(Saved::Repo(path.clone()));
            }
            settings.repo_names.remove(&path);
            self.save();
        }
    }

    /// Adds a repo, with its own team lead, to the current project.
    fn add_repo(&mut self, path: PathBuf) -> Task<Message> {
        let Some(project) = self
            .state
            .current
            .and_then(|pi| self.state.projects.get_mut(pi))
        else {
            return Task::none();
        };
        let problem = if !path.join(".git").exists() {
            Some("That folder is not a git repo (no .git inside).")
        } else if project.repos.iter().any(|r| r.path == path) {
            Some("That repo is already in the project.")
        } else {
            None
        };
        if let Some(problem) = problem {
            if let Some(settings) = &mut self.settings {
                settings.error = Some(problem.to_owned());
            }
            return Task::none();
        }
        let name = rename::default_name(&path, project.repos.iter().map(|r| r.name.as_str()));
        let (_, lead) = attach_repo(project, name.clone(), path.clone(), None);
        if let Some(chief) = project.chief().map(|a| a.id) {
            agent_note(
                project,
                chief,
                &format!("A repo was added to the project: `{name}`, team lead `{lead}`."),
            );
        }
        if let Some(settings) = &mut self.settings {
            settings.error = None;
        }
        self.save();
        origin_task(vec![path])
    }

    /// Opens the folder picker for one repo, unless its workers are busy.
    fn pick_folder_for(&mut self, repo: usize) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        let Some(project) = self.state.projects.get(pi) else {
            return Task::none();
        };
        let problem = workers_busy(project, repo);
        let refused = problem.is_some();
        if let Some(settings) = &mut self.settings {
            settings.error = problem;
        }
        if refused {
            return Task::none();
        }
        Task::perform(
            async {
                rfd::AsyncFileDialog::new()
                    .set_title("Pick the repo's new folder")
                    .pick_folder()
                    .await
                    .map(|folder| folder.path().to_path_buf())
            },
            move |path| Message::FolderChanged(pi, repo, path),
        )
    }

    /// Points a repo at another folder. Says why on the settings page if not.
    fn change_folder(&mut self, pi: usize, repo: usize, path: PathBuf) {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        let result = change_repo_folder(project, repo, path);
        let changed = result.is_ok();
        if let Some(settings) = &mut self.settings {
            settings.error = result.err();
        }
        if changed {
            self.save();
        }
    }

    /// Removes the current project from the app. Files on disk are not touched.
    fn delete_project(&mut self) {
        let (Some(pi), Some(settings)) = (self.state.current, &mut self.settings) else {
            return;
        };
        // The keys of what is still ending are project numbers.
        self.ending.retain(|(_, tree)| !tree.gone());
        if !self.turns.is_empty()
            || !self.ending.is_empty()
            || self.reviews.any_running()
            || self.reviews.any_ending()
        {
            settings.error = Some("Stop the running agents first.".to_owned());
            return;
        }
        if !settings.confirm_delete {
            settings.confirm_delete = true;
            return;
        }
        self.state.projects.remove(pi);
        self.reviews.clear();
        self.state.current = if self.state.projects.is_empty() {
            None
        } else {
            Some(0)
        };
        self.settings = None;
        self.focus = None;
        self.pulses.clear();
        self.selected = self.project().and_then(Project::chief).map(|a| a.id);
        self.save();
    }

    fn edit_form(&mut self, change: impl FnOnce(&mut Form)) -> Task<Message> {
        if let Some(form) = &mut self.form {
            change(form);
            form.error = None;
        }
        Task::none()
    }

    /// A folder may be on a slow network drive. Never probe it on the UI thread.
    fn edit_repos(&mut self, change: impl FnOnce(&mut Form)) -> Task<Message> {
        let Some(form) = &mut self.form else {
            return Task::none();
        };
        change(form);
        form.error = None;
        form.checks.clear();
        let id = model::fresh_key();
        form.pending_check = Some(id);
        let repos = form.repos.clone();
        Task::perform(
            safe_git::built(move || repos.iter().map(|raw| setup::inspect(raw)).collect()),
            move |checks| Message::FormChecked(id, checks),
        )
    }

    /// Picks default models from the tools that are really installed, so a
    /// user with only Codex does not start with Claude models.
    fn fit_models(&mut self) {
        let has = |key: &str| self.tools.iter().any(|t| t.key == key && t.state.ready());
        let (claude, codex, gemini) = (has("claude"), has("codex"), has("gemini"));
        let Some(form) = &mut self.form else {
            return;
        };
        if form.touched || claude {
            return;
        }
        if codex {
            form.chief = "codex".to_owned();
            form.workers = "codex".to_owned();
        } else if gemini {
            form.chief = "gemini:pro".to_owned();
            form.workers = "gemini:flash".to_owned();
        }
    }

    /// Moves the setup to another step. Going forward checks the step that
    /// is being left, so mistakes are caught where they are made.
    fn form_step(&mut self, step: usize) {
        let Some(form) = &mut self.form else {
            return;
        };
        form.error = None;
        if step > form.step && form.step == 1 {
            if let Some(problem) = form.repo_problem() {
                form.error = Some(problem);
                return;
            }
        }
        if step > form.step && form.step == 2 {
            if ModelSpec::parse(&form.chief).is_none() {
                form.error = Some("Pick a model for the orchestrator.".to_owned());
                return;
            }
            if !form
                .workers
                .split(',')
                .any(|w| ModelSpec::parse(w).is_some())
            {
                form.error = Some("Pick at least one worker model.".to_owned());
                return;
            }
        }
        form.step = step.min(3);
    }

    /// After the data on screen was swapped (demo on or off): forget
    /// everything that pointed into the old data.
    fn reset_screen(&mut self) {
        self.peek = [false, false];
        self.pane_layout = layout::panes(self.window_width(), self.pane_wants(), None);
        self.form = None;
        self.settings = None;
        self.focus = None;
        self.popup = None;
        self.input.clear();
        self.editor = iced::widget::text_editor::Content::new();
        discard_unsent(&std::mem::take(&mut self.images));
        for (_, draft) in self.drafts.drain() {
            discard_unsent(&draft.images);
        }
        self.pulses.clear();
        self.births.clear();
        self.ghosts.clear();
        self.motion = Default::default();
        self.seen.clear();
        self.moved.clear();
        self.watched = false;
        self.demo_step = 0;
        if self
            .state
            .current
            .is_some_and(|index| index >= self.state.projects.len())
        {
            self.state.current = None;
        }
        self.selected = self.project().and_then(Project::chief).map(|a| a.id);
    }

    pub fn is_demo(&self) -> bool {
        self.demo
    }

    /// Checks the form and, if it is fine, makes the project with its
    /// orchestrator and one team lead per repo.
    fn create_project(&mut self) -> Task<Message> {
        let Some(form) = &mut self.form else {
            return Task::none();
        };
        let mut project = match build_project(form) {
            Ok(project) => project,
            // A folder may have moved since the Repos step. Show the same
            // repair controls and keep the chosen task for when it is fixed.
            Err((1, _)) if form.step == 3 => return self.edit_repos(|form| form.step = 1),
            Err((step, error)) => {
                form.step = step;
                form.error = Some(error);
                return Task::none();
            }
        };
        let paths = project.repos.iter().map(|r| r.path.clone()).collect();
        project.profile = self.state.profile.unwrap_or_default();
        let chief_id = project.chief().map(|a| a.id);
        self.state.projects.push(project);
        self.state.current = Some(self.state.projects.len() - 1);
        self.selected = chief_id;
        self.form = None;
        self.save();
        origin_task(paths)
    }

    /// Whether the next Escape stops this agent: one was just pressed.
    pub fn stop_armed(&self, agent: AgentId) -> bool {
        self.escaped
            .is_some_and(|(id, at)| id == agent && at.elapsed() < ESC_AGAIN)
    }

    /// Whether a chat is on screen: the pane is open, wide enough for the
    /// chat, and has an agent's chat in it.
    fn chat_shown(&self) -> bool {
        self.form.is_none()
            && self.state.chat_open
            && self.panes().chat != layout::Pane::Rail
            && self
                .project()
                .zip(self.selected)
                .is_some_and(|(p, id)| p.agent(id).is_some())
    }

    /// The agent Escape stops: the one whose chat is open, while it works.
    fn stoppable(&self) -> Option<AgentId> {
        if self.demo
            || self.form.is_some()
            || !self.state.chat_open
            || self.panes().chat == layout::Pane::Rail
        {
            return None;
        }
        let project = self.state.projects.get(self.state.current?)?;
        let agent = project.agent(self.selected?)?;
        agent.busy.then_some(agent.id)
    }

    fn paste_image(&mut self, image: paste::PastedImage) -> Task<Message> {
        let key = self.draft_key();
        self.paste_image_into(key, image)
    }

    /// Adds a pasted image to the message box of the chat it was pasted in
    /// (`key`, taken when Ctrl+V was pressed). If the user has gone to another
    /// chat since, it waits in that chat's saved draft, not on screen (#518).
    fn paste_image_into(
        &mut self,
        key: Option<DraftKey>,
        image: paste::PastedImage,
    ) -> Task<Message> {
        let here = self.draft_key();
        if let Some(key) = key.filter(|key| Some(*key) != here) {
            let draft = self.drafts.entry(key).or_default();
            if draft.images.len() < paste::MAX_IMAGES {
                draft.images.push(image);
            } else {
                discard_unsent(std::slice::from_ref(&image));
                self.notice = Some(format!(
                    "A message can carry {} images at most.",
                    paste::MAX_IMAGES
                ));
            }
            return Task::none();
        }
        if self.images.len() < paste::MAX_IMAGES {
            self.images.push(image);
        } else {
            // Its file is not needed: the message cannot carry it.
            discard_unsent(std::slice::from_ref(&image));
            self.notice = Some(format!(
                "A message can carry {} images at most.",
                paste::MAX_IMAGES
            ));
        }
        focus::composer()
    }

    /// The user wrote to the picked agent.
    /// Sends what is typed in the chat box to the agent that is open there.
    fn send(&mut self) -> Task<Message> {
        // A pasted image still on its way belongs to this message.
        if self.adding_images > 0 {
            self.notice = Some(words::WAIT_FOR_IMAGE.to_owned());
            return Task::none();
        }
        let text = self.input.trim().to_owned();
        match self.selected {
            Some(id) if !text.is_empty() || !self.images.is_empty() => {
                // Save first: the box is only cleared if every image is saved.
                let paths = match self.save_images() {
                    Ok(paths) => paths,
                    Err(error) => {
                        self.notice = Some(format!("Could not save the image: {error}"));
                        return Task::none();
                    }
                };
                // Messages go to General until they are routed to cards, so
                // show where the message went (and mark what was open as read).
                // Only in the orchestrator's chat: a lead's chat has no threads.
                let in_chief = self
                    .project()
                    .and_then(|p| p.agent(id))
                    .is_some_and(|a| a.role == model::Role::Chief);
                // A message written in a card thread stays there.
                let mut thread = self.open_thread();
                if in_chief && thread == model::Thread::General {
                    let _ = self.apply_message(Message::OpenThread(model::Thread::General));
                }
                // "@card" in General sends the message to that card's thread.
                let mention = (in_chief && thread == model::Thread::General)
                    .then(|| self.project().and_then(|p| p.mentioned(&text)))
                    .flatten();
                if let Some(card) = mention {
                    thread = model::Thread::Card(card);
                }
                let text = match self.take_quote() {
                    Some(quote) => quote::with_quote(&text, &quote),
                    None => text,
                };
                let text = paste::with_images(&text, &paths);
                for (path, image) in paths.iter().zip(&self.images) {
                    self.sent_thumbs
                        .borrow_mut()
                        .insert(path.display().to_string(), Some(image.thumb.clone()));
                }
                self.images.clear();
                self.input.clear();
                if let Some(agent) = self
                    .state
                    .current
                    .and_then(|i| self.state.projects.get_mut(i))
                    .and_then(|p| p.agent_mut(id))
                {
                    agent.suggestion = None;
                }
                if let Some(id) = self.selected {
                    self.chat_rows.show_mine(id);
                }
                self.editor = iced::widget::text_editor::Content::new();
                // Told before the turn starts, which takes the notes.
                if in_chief {
                    self.tell_card(id, thread);
                }
                let task = self.answer_in(id, &text, in_chief.then_some(thread));
                if in_chief {
                    if let Some(card) = mention {
                        let at = self.state.current;
                        if let Some(project) = at.and_then(|at| self.state.projects.get_mut(at)) {
                            project.continued_line(id, card);
                        }
                    }
                }
                task
            }
            _ => Task::none(),
        }
    }

    /// Keeps the typed message as a card instead of steering the agent. An
    /// agent that is not working and not paused gets it at once, so a card
    /// is never left without a turn end to send it.
    fn hold(&mut self) -> Task<Message> {
        if self.adding_images > 0 {
            self.notice = Some(words::WAIT_FOR_IMAGE.to_owned());
            return Task::none();
        }
        let text = self.input.trim().to_owned();
        let (Some(pi), Some(id)) = (self.state.current, self.selected) else {
            return Task::none();
        };
        if text.is_empty() && self.images.is_empty() {
            return Task::none();
        }
        let thread = self.thread;
        let Some(agent) = self.state.projects[pi].agent_mut(id) else {
            return Task::none();
        };
        if !agent.busy && !agent.hold_paused {
            return self.send();
        }
        // The card keeps the images as files, so they survive a restart.
        let paths = match self.save_images() {
            Ok(paths) => paths,
            Err(error) => {
                self.notice = Some(format!("Could not save the image: {error}"));
                return Task::none();
            }
        };
        let text = match self.take_quote() {
            Some(quote) => quote::with_quote(&text, &quote),
            None => text,
        };
        let Some(agent) = self.state.projects[pi].agent_mut(id) else {
            return Task::none();
        };
        agent.hold(text, thread, paths);
        agent.suggestion = None;
        self.images.clear();
        self.input.clear();
        self.editor = iced::widget::text_editor::Content::new();
        self.save();
        Task::none()
    }

    /// A button on a held message. Only a click, or the end of a good turn,
    /// sends one; a stop by the user leaves them all where they are.
    fn held(&mut self, id: AgentId, held: u64, act: HeldAct) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        let Some(agent) = self.state.projects[pi].agent_mut(id) else {
            return Task::none();
        };
        match act {
            HeldAct::Steer => match agent.unhold(held) {
                Some(card) => self.say_held(pi, id, card, true),
                None => Task::none(),
            },
            HeldAct::Resume => {
                agent.hold_paused = false;
                let all = agent.unhold_all();
                let mut tasks = Vec::new();
                for card in all {
                    tasks.push(self.say_held(pi, id, card, false));
                }
                Task::batch(tasks)
            }
            HeldAct::Delete => {
                if let Some(card) = agent.unhold(held) {
                    discard_images(&card.images);
                }
                self.save();
                Task::none()
            }
            HeldAct::Edit => {
                if !self.input.trim().is_empty() || !self.images.is_empty() {
                    self.notice = Some(words::EDIT_BOX_BUSY.to_owned());
                    return Task::none();
                }
                match agent.unhold(held) {
                    Some(card) => {
                        // Put the images back in the box, as they were typed.
                        let folder = store::folder().map(|folder| folder.join("images"));
                        self.images = card
                            .images
                            .iter()
                            .filter_map(|path| paste::load_saved(path, folder.as_deref()?))
                            .collect();
                        if self.images.len() < card.images.len() {
                            self.notice = Some(words::EDIT_IMAGES_GONE.to_owned());
                        }
                        let task = self.update(Message::Input(card.text));
                        self.save();
                        task
                    }
                    None => Task::none(),
                }
            }
        }
    }

    /// Sends a held message as if it was typed now, in the thread it was
    /// typed in. `steer` interrupts a running turn, like Enter does.
    fn say_held(
        &mut self,
        pi: usize,
        id: AgentId,
        card: model::Held,
        steer: bool,
    ) -> Task<Message> {
        let busy = steer && self.state.projects[pi].agent(id).is_some_and(|a| a.busy);
        let steered = busy && self.interrupt_for_message(pi, id);
        if busy && !steered {
            self.notice = Some(
                "It could not be cut now; your message goes out when its step ends.".to_owned(),
            );
        }
        self.put_held(pi, id, card);
        self.after_change_steering(pi, steered.then_some(id))
    }

    /// Gives the agent a held message, filed in the thread it was typed in.
    fn put_held(&mut self, pi: usize, id: AgentId, card: model::Held) {
        self.chat_rows.show_mine(id);
        // An image file the user deleted since is left out, and said so.
        let (present, gone): (Vec<PathBuf>, Vec<PathBuf>) =
            card.images.iter().cloned().partition(|path| path.is_file());
        if !gone.is_empty() {
            self.notice = Some(if gone.len() == 1 {
                "1 image was no longer on this computer".to_owned()
            } else {
                format!("{} images were no longer on this computer", gone.len())
            });
        }
        // The image lines go with the text, as for a message typed now.
        let text = paste::with_images(&card.text, &present);
        self.deliver_user(pi, id, &text);
        if let Some(entry) = self.state.projects[pi]
            .agent_mut(id)
            .and_then(|a| a.transcript.last_mut())
        {
            entry.thread = card.thread;
        }
    }

    /// Held messages of a worker whose task is over are dropped, with a notice.
    fn drop_moot_held(&mut self, pi: usize) {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        let over: Vec<AgentId> = project
            .agents
            .iter()
            .filter(|a| !a.held.is_empty() && project.task_over(a))
            .map(|a| a.id)
            .collect();
        for id in over {
            if let Some(agent) = project.agent_mut(id) {
                let cards = std::mem::take(&mut agent.held);
                let n = cards.len();
                for card in &cards {
                    discard_images(&card.images);
                }
                agent.hold_paused = false;
                self.notice = Some(format!(
                    "Dropped {n} held message(s) for {}: its task is over.",
                    agent.name
                ));
            }
        }
    }

    /// Writes the attached images to files. Stops at the first one that
    /// cannot be saved.
    fn save_images(&self) -> Result<Vec<PathBuf>, String> {
        if self.images.is_empty() {
            return Ok(Vec::new());
        }
        let folder = store::folder().ok_or("there is no data folder")?;
        let folder = folder.join("images");
        self.images
            .iter()
            .map(|image| match &image.saved {
                // Already a file (it came back from a held message).
                Some(path) => Ok(path.clone()),
                None => paste::save(&folder, image),
            })
            .collect()
    }

    /// In a card thread the orchestrator is told which card the message is
    /// about. Call before `answer`: the turn it starts takes the notes.
    fn tell_card(&mut self, id: AgentId, thread: model::Thread) {
        let Some(project) = self
            .state
            .current
            .and_then(|at| self.state.projects.get_mut(at))
        else {
            return;
        };
        let model::Thread::Card(card) = thread else {
            return;
        };
        let Some(title) = project
            .cards
            .iter()
            .find(|c| c.id == card)
            .map(|c| quoted(&c.title))
        else {
            return;
        };
        if let Some(agent) = project.agent_mut(id) {
            agent.notes.push(format!(
                "[from system] The user wrote this in the thread of card #{card} (title: {title}). It is about that card."
            ));
        }
    }

    /// The message the user just wrote to the orchestrator belongs to the
    /// thread it was written in, and the answer will go there too.
    fn file_message(&mut self, id: AgentId, thread: model::Thread) {
        let Some(project) = self
            .state
            .current
            .and_then(|at| self.state.projects.get_mut(at))
        else {
            return;
        };
        let Some(agent) = project.agent_mut(id) else {
            return;
        };
        agent.reply_thread = thread;
        agent.turn_thread = thread;
        if let Some(entry) = agent
            .transcript
            .iter_mut()
            .rev()
            .find(|e| e.who == Who::User)
        {
            entry.thread = thread;
        }
    }

    /// The user pressed a button on a question. Only the first press counts.
    fn choose(&mut self, id: AgentId, question: u64, button: usize) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        let Some(agent) = self.state.projects[pi].agent_mut(id) else {
            return Task::none();
        };
        let choice = question::pending(agent)
            .filter(|(_, open)| open.id == question)
            .and_then(|(entry, open)| {
                let choice = question::choices(question::text(entry), &open.options)
                    .into_iter()
                    .nth(button)?;
                let asked = question::text(entry).to_owned();
                Some((choice, entry.repo_line.clone(), entry.thread, asked))
            });
        let Some((choice, repo_line, thread, asked)) = choice else {
            return Task::none();
        };
        question::answer(agent, &choice.label);
        // The app itself acts on the approval card of a new repo.
        if let Some(add_repo::RepoLine::Asked(request)) = repo_line {
            agent.needs_user = false;
            resume::user_wrote(agent);
            if button == 0 {
                if let Err(why) = self.create_repo(pi, id, &request, false) {
                    let project = &mut self.state.projects[pi];
                    agent_note(project, id, &repo_refused(&why));
                    // Wake it: after an approval it has no other news.
                    if let Some(agent) = project.agent_mut(id) {
                        agent.inbox.extend(agent.notes.pop());
                    }
                }
            } else {
                let text = format!(
                    "[from system] The user said not to create the repo `{}`. Nothing was created.",
                    request.name
                );
                if let Some(chief) = self.state.projects[pi].agent_mut(id) {
                    chief.inbox.push_back(text);
                }
            }
            return self.after_change(pi);
        }
        // The answer belongs to the thread of the question, and is a decision
        // the other threads should know.
        if let model::Thread::Card(card) = thread {
            let asked: String = asked.chars().take(60).collect();
            let what = format!("asked \"{asked}\", answered \"{}\"", choice.label);
            thread_brief::decide(&mut self.state.projects[pi], card, &what);
        }
        self.tell_card(id, thread);
        self.answer_in(id, &choice.reply, Some(thread))
    }

    /// Gives an agent a message from the user and lets it carry on.
    fn answer(&mut self, id: AgentId, text: &str) -> Task<Message> {
        self.answer_in(id, text, None)
    }

    /// `answer`, filed in `thread` before the turn starts, so the turn runs
    /// in that thread's chat.
    fn answer_in(
        &mut self,
        id: AgentId,
        text: &str,
        thread: Option<model::Thread>,
    ) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        let steered = self.state.projects[pi].agent(id).is_some_and(|a| a.busy);
        // A running live turn is not cut by a message: it waits as a held
        // message and goes out as the next turn on the same process when the
        // turn ends. "Send now" on the card (or `now` on a tell) cuts it.
        if steered && self.has_live_turn(id) {
            let thread = thread.unwrap_or(self.thread);
            if let Some(agent) = self.state.projects[pi].agent_mut(id) {
                agent.queue(text.to_owned(), thread);
            }
            self.save();
            return Task::none();
        }
        // On the per-turn runner a busy agent does not make the user wait:
        // its turn is stopped and a new one starts right away.
        let steered = steered && self.interrupt_for_message(pi, id);
        self.deliver_user(pi, id, text);
        if let Some(thread) = thread {
            self.file_message(id, thread);
        }
        self.after_change_steering(pi, steered.then_some(id))
    }

    /// Everything that a message from the user does to the agent and its
    /// cards, before its turn starts.
    fn deliver_user(&mut self, pi: usize, id: AgentId, text: &str) {
        let project = &mut self.state.projects[pi];
        if let Some(agent) = project.agent_mut(id) {
            agent.needs_user = false;
            // A typed message is not a yes to creating a repo.
            if question::pending(agent).is_some_and(|(entry, _)| entry.repo_line.is_some()) {
                agent.notes.push(
                    "[from system] The user typed instead of pressing Create, so no repo was created. Use `add_repo` again if they want it."
                        .to_owned(),
                );
            }
            // A typed message answers an open question too.
            question::answer(agent, text);
            // After a Stop, a message from the user lifts the pause too.
            if agent.stopped_by_user {
                agent.hold_paused = false;
            }
            resume::user_wrote(agent);
        }
        // An answer from the user clears "Needs you" on that worker's card.
        for card in project.cards.iter_mut().filter(|c| c.worker == id) {
            card.needs_user = false;
            card.fix_attempts = 0;
        }
        let cards: Vec<u64> = project
            .cards
            .iter()
            .filter(|c| c.worker == id)
            .map(|c| c.id)
            .collect();
        for card in cards {
            queue::reopen(project, card);
        }
        project.deliver(id, "user", text);
    }

    /// The only way an agent's process is stopped. It returns at once; the
    /// tool and all it started are asked to end and then killed. Until they
    /// are gone, `ending_of` lists them.
    fn halt(&mut self, pi: usize, id: AgentId, why: Halt) {
        // Marked first, so nothing can start it again in between.
        if why == Halt::User
            && let Some(agent) = self
                .state
                .projects
                .get_mut(pi)
                .and_then(|p| p.agent_mut(id))
        {
            resume::user_stopped(agent);
        }
        // The live process too, also when no turn is running: closed even if
        // it is idle. The mark is set above; the tree is killed, then stdin.
        end_live(&mut self.lives, &mut self.ending, (pi, id), true);
        // Without its entry, late output of the turn is ignored.
        if let Some(turn) = self.turns.remove(&(pi, id)) {
            // First, so nothing it calls from here on is carried out.
            drop(turn.pass);
            // The tree is told to end before the task, which holds the pipes.
            turn.tree.kill();
            turn.handle.abort();
            self.ending.retain(|(_, tree)| !tree.gone());
            self.ending.push(((pi, id), turn.tree));
        }
    }

    /// A turn of this agent runs in an open live process.
    pub(crate) fn has_live_turn(&self, id: AgentId) -> bool {
        let Some(pi) = self.state.current else {
            return false;
        };
        self.turns.contains_key(&(pi, id)) && self.lives.contains_key(&(pi, id))
    }

    /// The user pressed Interrupt: the turn ends, the process stays open and
    /// the next message is fast. Like a Stop, nothing starts the agent again
    /// until the user writes to it. Without a live turn it is a plain Stop.
    fn interrupt_by_user(&mut self, pi: usize, id: AgentId) {
        let key = (pi, id);
        let cut = self.turns.contains_key(&key)
            && self.lives.get(&key).is_some_and(session::Live::interrupt);
        if !cut {
            self.stop_by_user(pi, id);
            return;
        }
        if let Some(agent) = self.state.projects[pi].agent_mut(id) {
            resume::user_stopped(agent);
        }
        if let Some(turn) = self.turns.remove(&key) {
            drop(turn.pass);
            turn.handle.abort();
        }
        self.reset_turn(pi, id, "Interrupted by you.");
        if let Some(agent) = self.state.projects[pi].agent_mut(id) {
            agent.unsent = None;
            agent.hold_paused = true;
            question::cancel(agent);
        }
    }

    /// The process tree whose CPU shows a turn is alive: the live session's
    /// when the turn runs in one (the turn's own tree is empty then).
    pub(crate) fn watched_tree(&self, key: (usize, AgentId), turn: &Turn) -> Tree {
        match self.lives.get(&key) {
            Some(live) if !live.is_over() => live.tree(),
            _ => turn.tree.clone(),
        }
    }

    /// The stopped processes of an agent that have not ended yet.
    fn ending_of(&self, pi: usize, id: AgentId) -> Vec<Tree> {
        self.ending
            .iter()
            .filter(|(key, tree)| *key == (pi, id) && !tree.gone())
            .map(|(_, tree)| tree.clone())
            .collect()
    }

    /// The app is closing. What was running is picked up on the next start,
    /// so no agent counts as stopped by the user.
    fn halt_all(&mut self) {
        self.closing = true;
        self.outside = None;
        // Idle live processes too: nothing stays open after the app.
        let mut running: Vec<(usize, AgentId)> = self.turns.keys().copied().collect();
        running.extend(self.lives.keys().copied());
        running.sort_unstable_by_key(|(pi, id)| (*pi, *id));
        running.dedup();
        for (pi, id) in running {
            self.halt(pi, id, Halt::App);
        }
        self.reviews.abort_all();
    }

    /// The user pressed Stop.
    fn stop_by_user(&mut self, pi: usize, id: AgentId) {
        self.halt(pi, id, Halt::User);
        self.stop_turn(pi, id, "Stopped by you.");
        self.stop_reviews(pi, id);
        if let Some(agent) = self.state.projects[pi].agent_mut(id) {
            agent.unsent = None;
            agent.hold_paused = true;
            question::cancel(agent);
        }
        clear_lfs_lines(&mut self.state.projects[pi]);
    }

    /// Retry on the last answer: the user's message goes out again as a new
    /// turn, in its thread, and the old answer stays folded. Only while the
    /// agent is idle, and only for the answer the chat shows last, so a second
    /// click (or a stale one) starts nothing.
    fn retry_answer(&mut self, id: AgentId, answer: u64) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        let open = self.open_thread();
        let project = &mut self.state.projects[pi];
        let Some(agent) = project.agent(id) else {
            return Task::none();
        };
        let in_chief = agent.role == model::Role::Chief;
        let target = retry::target(project, agent, in_chief.then_some(open))
            .filter(|target| target.answer == answer && !retry::busy(agent));
        let Some(target) = target else {
            return Task::none();
        };
        // The orchestrator's message goes out again in the thread on screen.
        let Some((text, _)) = project
            .agent_mut(id)
            .and_then(|agent| retry::take(agent, target))
        else {
            return Task::none();
        };
        self.chat_rows.show_mine(id);
        if in_chief {
            self.tell_card(id, open);
        }
        self.answer_in(id, &text, in_chief.then_some(open))
    }

    /// Edit on the user's last message: its words, quote and images go back
    /// in the box to change and send again. The message stays in the chat and
    /// no answer is touched (Retry on the answer still works). Only for the
    /// message the chat shows as the user's last (a stale click does
    /// nothing), and only with a free box, so nothing typed is lost.
    fn edit_sent(&mut self, id: AgentId, entry: u64) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        let open = self.open_thread();
        let project = &self.state.projects[pi];
        let Some(agent) = project.agent(id).filter(|_| self.selected == Some(id)) else {
            return Task::none();
        };
        let thread = (agent.role == model::Role::Chief).then_some(open);
        if history::last(project, agent, thread) != Some(entry) {
            return Task::none();
        }
        let Some(sent) = agent.transcript.iter().find(|e| e.id == entry) else {
            return Task::none();
        };
        let parts = history::parts(&sent.text);
        let words = parts.words.to_owned();
        let quote = parts.quote;
        let paths: Vec<PathBuf> = parts.images.iter().map(PathBuf::from).collect();
        if !self.input.trim().is_empty() || !self.images.is_empty() || self.quote_here().is_some() {
            self.notice = Some(words::EDIT_BOX_BUSY.to_owned());
            return Task::none();
        }
        // The images come back from their saved files, as for a held message,
        // but as copies: the files still belong to the message in the chat, so
        // taking an image out of the box must not delete them. Sending saves
        // them again.
        let folder = store::folder().map(|folder| folder.join("images"));
        self.images = paths
            .iter()
            .filter_map(|path| paste::load_saved(path, folder.as_deref()?))
            .map(|mut image| {
                image.saved = None;
                image
            })
            .collect();
        if self.images.len() < paths.len() {
            self.notice = Some(words::EDIT_IMAGES_GONE.to_owned());
        }
        // A message without a quote leaves a quote waiting in another chat.
        if let Some((words, here)) = quote.zip(self.here()) {
            self.quote = Some(Quoted {
                project: here.0,
                agent: here.1,
                thread: here.2,
                words,
                reply: None,
            });
        }
        let input = self.update(Message::Input(words));
        self.walk = None;
        Task::batch([focus::composer(), input])
    }

    /// Tries again: makes the worker's folder if that failed, otherwise asks
    /// the agent to carry on.
    fn retry(&mut self, id: AgentId) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        let project = &mut self.state.projects[pi];
        let Some(agent) = project.agent(id) else {
            return Task::none();
        };
        let folder = project.cards.iter().find(|c| c.worker == id);
        if self.tidying.contains(&agent.cwd)
            || folder.is_some_and(|c| self.tidying.contains(&c.worktree))
        {
            self.notice =
                Some("Its folder is being removed right now; try again in a moment.".to_owned());
            return Task::none();
        }
        if project.archived(agent) {
            let card = project.cards.iter().find(|c| c.worker == id).map(|c| c.id);
            if !card.is_some_and(|card| status::reopen(project, card)) {
                self.notice = Some("Another worker has this task now.".to_owned());
                return Task::none();
            }
            // Its folder may still be gone, so it is made again.
            if let Some(agent) = project.agent_mut(id) {
                agent.ready = false;
                self.missing.remove(&agent.cwd);
            }
            let remake = self.retry(id);
            let carry_on = self.answer(id, "Please try again and finish your task.");
            return Task::batch([remake, carry_on]);
        }
        let Some(agent) = project.agent(id) else {
            return Task::none();
        };
        let pr = project
            .cards
            .iter()
            .find(|c| c.worker == id)
            .and_then(|c| c.pr.as_ref());
        let text = match pr.filter(|pr| pr.placement().2 && agent.error.is_empty()) {
            Some(pr) => format!(
                "Pull request #{}: {}. Fix it on your branch and push.",
                pr.number,
                pr.placement().1
            ),
            None => "Please try again and finish your task.".to_owned(),
        };
        if agent.ready {
            return self.answer(id, &text);
        }
        let folder = project
            .cards
            .iter()
            .find(|c| c.worker == id)
            .and_then(|card| {
                let repo = project.repos.get(card.repo)?;
                let seed = seed::Job::for_repo(repo, project.full_access);
                Some((
                    card.id,
                    repo.path.clone(),
                    card.worktree.clone(),
                    card.branch.clone(),
                    seed,
                ))
            });
        let Some((card, repo, worktree, branch, seed)) = folder else {
            return Task::none();
        };
        if let Some(agent) = project.agent_mut(id) {
            agent.error.clear();
        }
        queue::reopen(project, card);
        let task = Task::perform(
            github::add_worktree(repo, worktree, branch, seed, None),
            move |result| Message::Worktree(pi, card, result),
        );
        Task::batch([task, self.after_change(pi)])
    }

    /// Stops an agent's running turn and says why in its chat.
    fn stop_turn(&mut self, pi: usize, id: AgentId, why: &str) {
        self.halt(pi, id, Halt::App);
        self.reset_turn(pi, id, why);
    }

    /// What the agent shows and keeps once its turn is over.
    fn reset_turn(&mut self, pi: usize, id: AgentId, why: &str) {
        // A stopped turn is news for a kept folder: look at it again.
        let cards: Vec<u64> = self.state.projects[pi]
            .cards
            .iter()
            .filter(|c| c.worker == id)
            .map(|c| c.id)
            .collect();
        for card in cards {
            self.kept_looks.remove(&(pi, card));
        }
        if let Some(agent) = self.state.projects[pi].agent_mut(id) {
            agent.busy = false;
            agent.in_flight = false;
            // A resend that is cut is over; the next turn is a new one.
            agent.resume.resent = false;
            agent.activity.clear();
            agent.turn_text.clear();
            agent.live.clear();
            agent.outbox.clear();
            agent.resume.paused_until = 0;
            agent.push(Who::System, why);
        }
    }

    /// The user has something new to say to a busy agent. With a live
    /// process the turn is cut and the process stays: the message then goes
    /// out as the next turn on it, after the one `result` of the cut turn
    /// (one message, one turn, one result). Without any live process the
    /// turn is stopped, as on main. With one, only a successful cut counts:
    /// when the turn runs elsewhere (the process closed) or an earlier cut is
    /// still open, nothing is done and the message waits for the end of the
    /// turn; only a Stop halts a live process. True when the turn was cut or
    /// stopped. Never a Stop: no mark, and a later Stop still wins.
    fn interrupt_for_message(&mut self, pi: usize, id: AgentId) -> bool {
        self.interrupt_saying(pi, id, "Interrupted to read your message.")
    }

    /// `interrupt_for_message`, saying `why` in the agent's chat when a live
    /// step is cut.
    fn interrupt_saying(&mut self, pi: usize, id: AgentId, why: &str) -> bool {
        let key = (pi, id);
        if !self.lives.contains_key(&key) {
            self.interrupt(pi, id);
            return true;
        }
        let cut = self.turns.contains_key(&key)
            && self.lives.get(&key).is_some_and(session::Live::interrupt);
        if !cut {
            return false;
        }
        if let Some(turn) = self.turns.remove(&key) {
            drop(turn.pass);
            turn.handle.abort();
        }
        self.reset_turn(pi, id, why);
        let project = &mut self.state.projects[pi];
        if let Some(agent) = project.agent_mut(id)
            && agent.unsent.is_some()
        {
            outbox::put_back(agent);
            project.order_lead_mail(id);
        }
        true
    }

    /// Only an explicit urgent message from above can bypass the lead's
    /// safe point. Automatic pauses must preserve pending actions.
    fn cut_for_mail(&mut self, pi: usize, target: AgentId, pause: Option<route::Pause>) -> bool {
        let key = (pi, target);
        let Some(agent) = self.state.projects[pi].agent(target) else {
            return false;
        };
        let Some(turn) = self.turns.get(&key) else {
            return false;
        };
        if !agent.busy || !self.lives.contains_key(&key) {
            return false;
        }
        if pause.is_some()
            && (agent.outbox.waiting().next().is_some()
                || actions::writing_block(&agent.turn_text, &agent.live))
        {
            return false;
        }
        // A question can also arrive directly after the ten-minute mark.
        let pause = match pause {
            Some(_) if turn.sent.elapsed().as_secs() >= route::LONG_STEP => {
                Some(route::Pause::LongStep)
            }
            other => other,
        };
        let why = match pause {
            None => "Interrupted to read your message.",
            Some(route::Pause::Question) => QUESTION_CUT,
            Some(route::Pause::LongStep) => LONG_STEP_CUT,
        };
        if !self.interrupt_saying(pi, target, why) {
            return false;
        }
        if pause == Some(route::Pause::LongStep)
            && let Some(agent) = self.state.projects[pi].agent_mut(target)
        {
            agent.notes.push(CARRY_ON.to_owned());
        }
        true
    }

    /// Retry questions that arrived during a cut or an action block. Only
    /// inspect live turns, and only schedule work for projects we changed.
    fn cut_waiting_leads(&mut self, now: Instant) -> Vec<Task<Message>> {
        let mut due = BTreeMap::<usize, Vec<_>>::new();
        for &(pi, id) in self.lives.keys() {
            let Some(turn) = self.turns.get(&(pi, id)) else {
                continue;
            };
            let Some(project) = self.state.projects.get(pi) else {
                continue;
            };
            let Some(agent) = project.agent(id).filter(|a| a.busy && !a.inbox.is_empty()) else {
                continue;
            };
            let waiting = agent.inbox.iter().map(|line| project.worker_asks(line));
            let ran = now.saturating_duration_since(turn.sent).as_secs();
            if let Some(why) = route::pause(&agent.role, ran, waiting) {
                due.entry(pi).or_default().push((id, why));
            }
        }
        let mut tasks = Vec::new();
        for (pi, leads) in due {
            let mut cut = false;
            for (id, why) in leads {
                cut |= self.cut_for_mail(pi, id, Some(why));
            }
            if cut {
                tasks.push(self.after_change(pi));
            }
        }
        tasks
    }

    /// Stops a turn because the user has something new to say.
    fn interrupt(&mut self, pi: usize, id: AgentId) {
        self.stop_turn(pi, id, "Interrupted to read your message.");
        // A turn stopped this early may not have reached the tool, so its
        // messages go into the next turn again.
        if let Some(agent) = self.state.projects[pi].agent_mut(id) {
            outbox::put_back(agent);
        }
    }

    /// One step of the speed script of `--demo --big --bench` with
    /// `SUGENTO_PERF=1`: it waits, does one thing and prints what it cost.
    fn bench(&mut self, step: u32) -> Task<Message> {
        use iced::widget::text_editor::{Action, Edit};
        // The input probe of `SUGENTO_PERF=1` (any data): it only prints.
        if step == PROBE {
            perf::answered();
            return Task::none();
        }
        // Never run the script on real data (it opens chats and types keys).
        if !self.demo {
            return iced::exit();
        }
        let wait = |ms: u64, next: u32| {
            Task::perform(tokio::time::sleep(Duration::from_millis(ms)), move |()| {
                Message::Bench(next)
            })
        };
        let chief = self.project().and_then(|p| p.chief()).map(|a| a.id);
        let lead = self.project().and_then(|p| {
            let mut all = p.agents.iter();
            all.find(|a| matches!(a.role, Role::Lead { .. }))
                .map(|a| a.id)
        });
        let act = |app: &mut Self, name: &str, message: Message| {
            perf::action(name);
            app.update(message)
        };
        match step {
            0 => {
                perf::report("start");
                wait(8000, 1)
            }
            1 => {
                perf::report("settling after start (8 s)");
                wait(10_000, 2)
            }
            2 => {
                perf::report("idle, nothing moving (10 s)");
                // What one save of this state costs (the demo saves nothing).
                let start = Instant::now();
                let text = serde_json::to_string(&self.state).unwrap_or_default();
                let serialized = start.elapsed();
                let path = std::env::temp_dir().join("sugento-bench-state.json");
                let _ = std::fs::write(&path, &text);
                let _ = std::fs::remove_file(&path);
                eprintln!(
                    "PERF save: {} KB, serialize {:.1} ms, serialize and write {:.1} ms",
                    text.len() / 1024,
                    serialized.as_secs_f64() * 1000.0,
                    start.elapsed().as_secs_f64() * 1000.0
                );
                perf::report("save");
                let card = self.project().and_then(|p| p.cards.get(4)).map(|c| c.id);
                let open = card.map_or(Task::none(), |id| {
                    act(self, "open a card popup", Message::OpenCard(id))
                });
                Task::batch([open, wait(2000, 3)])
            }
            3 => {
                perf::report("card popup open (2 s)");
                let close = act(self, "close the popup", Message::ClosePopup);
                Task::batch([close, wait(2000, 4)])
            }
            4 => {
                perf::report("popup closed (2 s)");
                let switch = act(self, "switch project", Message::SelectProject(1));
                Task::batch([switch, wait(2000, 5)])
            }
            5 => {
                perf::report("other project (2 s)");
                let back = act(self, "switch project back", Message::SelectProject(0));
                Task::batch([back, wait(2000, 6)])
            }
            6 => {
                perf::report("first project again (2 s)");
                let open = act(
                    self,
                    "open Ctrl+K",
                    Message::Shortcut(shortcuts::Shortcut::Palette),
                );
                Task::batch([open, wait(2000, 7)])
            }
            7 => {
                perf::report("Ctrl+K open (2 s)");
                let close = self.update(Message::Shortcut(shortcuts::Shortcut::Palette));
                // A short chat now, so the next step opens the long one.
                let short = lead.map_or(Task::none(), |id| {
                    act(
                        self,
                        "close Ctrl+K, open a short chat",
                        Message::SelectAgent(id),
                    )
                });
                Task::batch([close, short, wait(2000, 8)])
            }
            8 => {
                perf::report("short chat open (2 s)");
                let open = chief.map_or(Task::none(), |id| {
                    act(self, "open a long chat", Message::SelectAgent(id))
                });
                Task::batch([open, wait(3000, 9)])
            }
            9 => {
                perf::report("long chat open (3 s)");
                wait(0, 100)
            }
            100..200 => {
                let key = if step % 10 == 9 { ' ' } else { 'a' };
                let typed = act(self, "type", Message::Edit(Action::Edit(Edit::Insert(key))));
                let next = if step < 199 {
                    wait(100, step + 1)
                } else {
                    wait(1000, 200)
                };
                Task::batch([typed, next])
            }
            200 => {
                perf::typing();
                perf::report("typing 100 keys, 10 a second, in a long chat (11 s)");
                wait(5000, 201)
            }
            201 => {
                perf::report("idle with the long chat and typed text (5 s)");
                // Reduce motion stops the spinners and the working cards'
                // pulse: nothing on screen moves any more.
                self.state.reduce_motion = true;
                wait(10_000, 202)
            }
            _ => {
                perf::report("idle, nothing moves (Reduce motion on, 10 s)");
                iced::exit()
            }
        }
    }

    /// Recomputes the board, saves, and starts any agent that has mail.
    fn after_change(&mut self, pi: usize) -> Task<Message> {
        self.after_change_steering(pi, None)
    }

    /// Like `after_change`, when the user just interrupted the agent `steered`.
    fn after_change_steering(&mut self, pi: usize, steered: Option<AgentId>) -> Task<Message> {
        self.drop_moot_held(pi);
        let queued = self.start_queued(pi);
        if let Some(project) = self.state.projects.get_mut(pi) {
            project.refresh_cards();
            project.archive_threads();
        }
        self.save();
        Task::batch([queued, self.pump(pi, steered)])
    }

    /// Starts a worker for every queued task that may start now.
    fn start_queued(&mut self, pi: usize) -> Task<Message> {
        if self.demo {
            return Task::none();
        }
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        queue::report_blocked(project);
        let mut tasks = Vec::new();
        let mut batches: BTreeMap<usize, Vec<base::Request>> = BTreeMap::new();
        for item in queue::ready(project) {
            let project = &self.state.projects[pi];
            let Some(lead) = project.lead_of(item.repo).map(|a| a.id) else {
                continue;
            };
            if !self.check_bases {
                tasks.push(self.start_worker(
                    pi,
                    lead,
                    item.repo,
                    item.title,
                    item.task,
                    item.branch,
                    item.model,
                    Some(item.issue),
                    None,
                ));
                continue;
            }
            if !self.base_checks.contains_key(&(pi, item.repo)) {
                batches
                    .entry(item.repo)
                    .or_default()
                    .push(base_request(project, &item));
            }
        }
        for (repo, requests) in batches {
            let path = self.state.projects[pi].repos[repo].path.clone();
            self.base_checks
                .insert((pi, repo), (path.clone(), requests.clone()));
            let count = requests.len();
            let check = async move {
                tokio::task::spawn_blocking(move || {
                    base::check(&path, &requests, safe_git::fetch_head)
                })
                .await
                .unwrap_or_else(|_| vec![base::Base::Ready(None); count])
            };
            tasks.push(Task::perform(check, move |results| {
                Message::BaseChecked(pi, repo, results)
            }));
        }
        Task::batch(tasks)
    }

    fn on_base_checked(
        &mut self,
        pi: usize,
        repo: usize,
        results: Vec<base::Base>,
    ) -> Task<Message> {
        let Some((path, requests)) = self.base_checks.remove(&(pi, repo)) else {
            return Task::none();
        };
        if self.demo
            || self
                .state
                .projects
                .get(pi)
                .and_then(|p| p.repos.get(repo))
                .is_none_or(|r| r.path != path)
        {
            return Task::none();
        }
        let mut tasks = Vec::new();
        for (request, result) in requests.into_iter().zip(results) {
            let project = &mut self.state.projects[pi];
            // Re-evaluate slots, cancellations and branch collisions after each
            // start. A changed branch needs a new check, never this result.
            let item = queue::ready(project)
                .into_iter()
                .find(|item| item.repo == repo && item.issue == request.issue);
            let (Some(item), Some(lead)) = (item, project.lead_of(repo).map(|a| a.id)) else {
                continue;
            };
            if base_request(project, &item) != request {
                continue;
            }
            match result {
                base::Base::Behind(why) => {
                    queue::hold(project, repo, item.issue, &why, model::now())
                }
                base::Base::Ready(start) => tasks.push(self.start_worker(
                    pi,
                    lead,
                    repo,
                    item.title,
                    item.task,
                    item.branch,
                    item.model,
                    Some(item.issue),
                    start,
                )),
            }
        }
        tasks.push(self.after_change(pi));
        Task::batch(tasks)
    }

    /// Spawns a worker, notes it in the queue and animates its new card.
    #[allow(clippy::too_many_arguments)]
    fn start_worker(
        &mut self,
        pi: usize,
        lead: AgentId,
        repo: usize,
        title: String,
        task: String,
        branch: Option<String>,
        model: Option<String>,
        issue: Option<u64>,
        start: Option<String>,
    ) -> Task<Message> {
        let print = outbox::spawn_print(&title, &task, branch.as_deref(), issue);
        let project = &mut self.state.projects[pi];
        let before = project.cards.len();
        let worktree = spawn_worker(
            project, pi, lead, repo, title, task, branch, model, issue, start,
        );
        if project.cards.len() > before
            && let Some(card) = project.cards.last_mut()
        {
            card.marks.spawn = Some(print);
            let card = card.id;
            if let Some(issue) = issue {
                queue::started(project, repo, issue, card);
            }
            if !self.hidden && !self.state.reduce_motion {
                self.births.push(Birth {
                    project: pi,
                    lead,
                    card,
                    at: Instant::now(),
                });
            }
        }
        worktree
    }

    /// Looks at the cards' folders away from the UI thread: a slow or
    /// unplugged drive must not freeze the window.
    fn look_at_folders(&mut self) -> Task<Message> {
        let folders: Vec<_> = self
            .state
            .projects
            .iter()
            .flat_map(status::folders)
            .collect();
        if folders.is_empty() {
            return Task::none();
        }
        self.looking = true;
        let look = move || {
            folders
                .into_iter()
                .map(|(worktree, repo)| {
                    let seen = status::look(&worktree, &repo);
                    (worktree, seen)
                })
                .collect()
        };
        Task::perform(tokio::task::spawn_blocking(look), |seen| {
            Message::Folders(seen.unwrap_or_default())
        })
    }

    /// Closes or reopens cards by what the look at their folders found.
    fn on_folders(&mut self, seen: Vec<(PathBuf, status::Seen)>) -> Task<Message> {
        self.looking = false;
        let seen: HashMap<_, _> = seen.into_iter().collect();
        self.missing.retain(|folder, _| seen.contains_key(folder));
        let now = model::now();
        let mut tasks = Vec::new();
        for pi in 0..self.state.projects.len() {
            let project = &mut self.state.projects[pi];
            let closed =
                |project: &Project| project.cards.iter().map(|c| c.closed).collect::<Vec<_>>();
            let before = closed(project);
            status::check_folders(project, &seen, &mut self.missing, now);
            if closed(project) != before {
                tasks.push(self.after_change(pi));
            }
        }
        Task::batch(tasks)
    }

    /// Starts a turn for every free agent that has messages waiting.
    /// An interrupted agent (`steered`) goes first and never waits.
    fn pump(&mut self, pi: usize, steered: Option<AgentId>) -> Task<Message> {
        if self.closing {
            return Task::none();
        }
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        let mut tasks = Vec::new();
        clear_lfs_lines(project);
        // A closed card's thread is archived: its chat is not kept.
        project.archive_threads();
        // The live process belongs to the last turn, even if new mail has
        // already changed reply_thread. Let a running answer finish, but
        // never resume its chat, even if the card reopens in the meantime.
        if let Some(chief) = project.chief()
            && let model::Thread::Card(card) = chief.cut_thread
            && !project.open_threads.contains(&card)
        {
            let key = (pi, chief.id);
            if let Some(turn) = self.turns.get_mut(&key) {
                turn.discard_chat = true;
            } else {
                end_live(&mut self.lives, &mut self.ending, key, false);
            }
        }
        let first = project.agents.iter().position(|a| Some(a.id) == steered);
        for index in first.into_iter().chain(0..project.agents.len()) {
            let agent = &project.agents[index];
            if agent.busy || !agent.ready || agent.inbox.is_empty() || !resume::may_start(agent) {
                continue;
            }
            if project.archived(agent) {
                continue;
            }
            // Its folder is being checked for removal: no turn starts in it
            // until that is over (the message waits in the inbox).
            if self.tidying.contains(&agent.cwd) {
                continue;
            }
            // An ended task runs again only when the user writes to it.
            if project.rests(agent) {
                continue;
            }
            // No turn is started in a folder the last look did not find.
            if self.missing.contains_key(&agent.cwd) {
                let why = format!("Its folder is missing: {}", agent.cwd.display());
                project.agents[index].error = why;
                continue;
            }
            // A worker's prompt says whether its repo uses Git LFS. That is
            // looked up in the background; the turn waits (its mail stays in
            // the inbox) until the answer is there and starts then.
            if let Some(repo) = prompts::lfs_repo(project, agent) {
                if prompts::lfs_claim(&repo) {
                    tasks.push(lfs_look(repo.clone()));
                    tasks.push(lfs_limit_wake(repo.clone()));
                }
                let Role::Worker { card, .. } = agent.role else {
                    unreachable!("lfs_repo is for workers")
                };
                if !prompts::lfs_ready(&repo) {
                    // Show why it waits, unless the worker wrote a line itself.
                    if let Some(c) = project.cards.iter_mut().find(|c| c.id == card)
                        && c.design.status_line.is_empty()
                    {
                        c.design.status_line = prompts::LFS_WAIT_LINE.to_owned();
                    }
                    continue;
                }
                if let Some(c) = project.cards.iter_mut().find(|c| c.id == card)
                    && c.design.status_line == prompts::LFS_WAIT_LINE
                {
                    c.design.status_line.clear();
                }
            }
            let steered = first == Some(index);
            // The interrupted agent only takes back the place it just had.
            let team = project.agents.iter().map(|a| (&a.role, a.busy));
            let max_running = project.max_running.saturating_sub(self.reviews.running(pi));
            if !steered && !may_start(&agent.role, team, max_running) {
                continue;
            }
            // A worker waits while its repo already has as many workers
            // running as the user allows there.
            if !steered && let Role::Worker { repo, .. } = agent.role {
                let limit = project.repos.get(repo).map_or(0, |r| r.max_workers);
                let busy = project
                    .agents
                    .iter()
                    .filter(|a| {
                        a.busy && matches!(a.role, Role::Worker { repo: r, .. } if r == repo)
                    })
                    .count();
                if limit > 0 && busy >= limit {
                    continue;
                }
            }
            self.last_turn += 1;
            let number = self.last_turn;
            let id = agent.id;
            let server = self.mcp.as_ref().filter(|_| has_mcp(agent.spec.provider));
            let owner = mcp::Owner {
                project: pi,
                agent: id,
                turn: number,
            };
            let mut project_config: Option<String> = None;
            let mut pass = match server
                .filter(|_| !agent.block_next || agent.tool_changed)
                .map(|server| match agent.spec.provider {
                    Provider::Codex => server.pass_codex(owner, agent.role.clone()),
                    _ => server.pass(owner, agent.role.clone()),
                })
                .transpose()
            {
                Ok(pass) => pass,
                Err(error) => {
                    let why = format!("{} runs without tools: {error}", agent.name);
                    if let Some(server) = server {
                        server.log(&why);
                    }
                    self.notice = Some(why);
                    None
                }
            };
            let wanted = server.is_some();
            // The orchestrator's turn takes only what belongs to its thread.
            let (notes, mail) = thread_brief::take(project, index);
            let agent = &project.agents[index];
            let card = thread_card(project, agent);
            // A live process belongs to one chat. Even a new card with no
            // session id must never inherit General's live Claude process.
            let switched_chat = agent.role == Role::Chief && agent.cut_thread != agent.reply_thread;
            let reopening = project.live_session
                && matches!(agent.spec.provider, Provider::Claude | Provider::Codex)
                && !self.live_off.contains(&(pi, id))
                && self.lives.get(&(pi, id)).is_none_or(session::Live::is_over);
            let (preamble, instructions) = opening_in(project, agent, wanted, pass.is_some(), card);
            // A card thread has its own short chat: it is told the card and
            // the project, not the General history. A new chat gets the whole
            // brief; after that only what changed is told.
            let told = card.and_then(|card| {
                let held = agent.chats.get(&card).filter(|c| c.session.is_some());
                let (said, told) =
                    thread_brief::tell_in(project, card, held.map(|c| &c.told), reopening)?;
                Some((card, said, told))
            });
            // General hears each decision made in a card thread once.
            let general = (told.is_none() && agent.role == Role::Chief)
                .then(|| thread_brief::General::new(project, agent));
            let said = match &told {
                Some((_, said, _)) => said.clone(),
                None if general.is_some() => thread_brief::for_general_chat(project, agent),
                None => None,
            };
            let brief = told.map(|(card, _, told)| (card, told));
            // The brief is part of the opening, not a note: a stopped turn
            // leaves no copy of it behind to be said twice.
            let opening_len = preamble.len();
            let preamble = match said {
                Some(said) => format!("{said}\n\n{preamble}"),
                None => preamble,
            };
            let opening = preamble.len() - opening_len..preamble.len();
            let full_access = project.full_access;
            let agent = &mut project.agents[index];
            agent.block_next = false;
            // Notes too: a failed turn leaves its mail there.
            let told: Vec<String> = notes.iter().chain(&mail).cloned().collect();
            agent.turn_mail = agent.mail_ids(told.iter());
            let prompt = turn_prompt(preamble, steered, &notes, &mail);
            agent.busy = true;
            agent.in_flight = true;
            agent.turn_thread = agent.reply_thread;
            agent.cut_thread = agent.turn_thread;
            agent.goal_edited = false;
            agent.removed_decisions.clear();
            // A new turn proposes again, or the box has no suggestion.
            agent.suggestion = None;
            // Started by a message of the user, or only by mail?
            let mark = agent.turn_mark;
            // A resend is the same turn again: it keeps its starter.
            if !agent.resume.resent {
                agent.turn_user_entry = agent
                    .transcript
                    .iter()
                    .rev()
                    .find(|e| e.who == Who::User && e.id > mark)
                    .map(|e| e.id);
            }
            agent.turn_mark = agent.last_entry;
            let tool_changed = std::mem::take(&mut agent.tool_changed);
            agent.activity = "Thinking".to_owned();
            agent.turn_text.clear();
            agent.rows.clear();
            agent.turn_started = model::now();
            agent.activity_at = agent.turn_started;
            agent.stage = stage::Stage::Other;
            agent.heard = agent.turn_started;
            agent.error.clear();
            agent.reported = false;
            agent.silent = false;

            resume::started(project, id, &notes, &mail);
            let agent = &project.agents[index];
            // A worker also gets its repo's own servers.
            if let (Some(pass), Role::Worker { repo, .. }) = (&mut pass, &agent.role)
                && let Some(found) = project.repos.get(*repo)
                && !project.sugento_tools_only
                // Codex does not read the file.
                && agent.spec.provider == Provider::Claude
            {
                let approved = found.mcp_approved.as_deref();
                let load = mcp::project::check(&found.path, approved, full_access);
                self.mcp_asks.remove(&found.path);
                match load {
                    mcp::project::Load::Nothing => {}
                    mcp::project::Load::Ready(config) => {
                        if let Err(error) = pass.add_project(&config) {
                            self.notice = Some(format!("Project tools not loaded: {error}"));
                        }
                        project_config = Some(config);
                    }
                    mcp::project::Load::Unapproved(ask) => {
                        self.mcp_asks.insert(found.path.clone(), ask);
                    }
                    mcp::project::Load::Broken(why) => {
                        let name = &found.name;
                        self.notice = Some(format!("{name}: `.mcp.json` was skipped: {why}"));
                    }
                    mcp::project::Load::NeedsFullAccess => {
                        let agent = &mut project.agents[index];
                        if !agent.transcript.iter().any(|e| e.text == NO_PROJECT_TOOLS) {
                            agent.push(Who::System, NO_PROJECT_TOOLS);
                        }
                    }
                }
            }
            // The repo's approved skills, commands and agents. Only an agent's
            // own turn asks (a reviewer's never does), Claude only, and not
            // when the project passes Sugento's tools only.
            let agent = &project.agents[index];
            let files = if agent.spec.provider == Provider::Claude && !project.sugento_tools_only {
                claude_files::for_turn(Some(&agent.role), &project.repos)
            } else {
                claude_files::Turn::default()
            };
            if let Role::Lead { repo } | Role::Worker { repo, .. } = agent.role
                && let Some(found) = project.repos.get(repo)
            {
                self.claude_asks.remove(&found.path);
            }
            self.claude_asks.extend(files.asks);
            if let Some(why) = files.broken.into_iter().next() {
                self.notice = Some(why);
            }
            let agent = &project.agents[index];
            #[cfg(test)]
            let said_prompt = prompt.clone();
            let request = TurnRequest {
                provider: agent.spec.provider,
                model: agent.spec.model.clone(),
                effort: agent.spec.effort.clone(),
                cwd: agent.cwd.clone(),
                session: match &brief {
                    Some((card, _)) => agent.chats.get(card).and_then(|c| c.session.clone()),
                    None => agent.session.clone(),
                },
                prompt,
                full_access,
                mcp: pass.as_ref().map(mcp::Pass::attach),
                plugins: files.bundles,
            };
            let requested_spec = ModelSpec {
                provider: request.provider,
                model: request.model.clone(),
                effort: request.effort.clone(),
            };
            let resumed = request.provider == Provider::Claude && request.session.is_some();
            let tree = Tree::default();
            let run_tree = tree.clone();
            let allowed = resume::may_start(&project.agents[index]);
            // Whether this turn has Sugento's tools, with a pass of its own or
            // the live process's.
            let tools = pass.is_some();
            // A live session only when switched on, for Claude or Codex, and when this
            // turn can use the open process; otherwise the usual per-turn
            // runner, which is also the fallback for any error. Nothing is
            // opened for an agent that may not start now.
            // An Interrupt that got no answer closed the process: this agent
            // uses one process per message from now on.
            if self.lives.get(&(pi, id)).is_some_and(|l| l.timed_out()) {
                live_fallback(
                    &mut self.live_off,
                    &mut self.live_lines,
                    (pi, id),
                    "the interrupt got no answer in time",
                );
            }
            let wants_live = project.live_session
                && matches!(request.provider, Provider::Claude | Provider::Codex)
                && allowed
                && !self.live_off.contains(&(pi, id));
            if !wants_live
                || tool_changed
                || switched_chat
                || !self
                    .lives
                    .get(&(pi, id))
                    .is_some_and(|open| open.fits(&request))
            {
                end_live(&mut self.lives, &mut self.ending, (pi, id), false);
            }
            // Room for a new process: the longest idle one goes first.
            if wants_live && !self.lives.contains_key(&(pi, id)) {
                close_idle_lives(
                    &mut self.lives,
                    &mut self.ending,
                    &self.turns,
                    Duration::MAX,
                    LIVE_CAP - 1,
                );
            }
            // An earlier turn of this agent may still be ending, in the same
            // folder and chat session. This one starts after it.
            let earlier: Vec<Tree> = self
                .ending
                .iter()
                .filter(|(key, tree)| *key == (pi, id) && !tree.gone())
                .map(|(_, tree)| tree.clone())
                .collect();
            let live = if !wants_live {
                None
            } else if let Some(open) = self.lives.get(&(pi, id)) {
                // The open process keeps its own token; this turn's is not
                // needed and is revoked here.
                drop(pass.take());
                Some(open.clone())
            } else if self.lives.len() < LIVE_CAP {
                let fresh = session::Live::new(&request);
                // The token and its files now belong to the process.
                if let Some(own) = pass.take() {
                    fresh.adopt(own);
                }
                self.lives.insert((pi, id), fresh.clone());
                Some(fresh)
            } else {
                // All of them have a turn running: this one runs alone.
                None
            };
            let bind = request
                .mcp
                .as_ref()
                .map(|_| (owner, project.agents[index].role.clone()));
            let used_live = live.is_some();
            // If this turn has to run on the per-turn runner after all (the
            // process was closed), it gets a token of its own, with the
            // same repo servers.
            if let (true, Some(live), Some(server)) = (tools, &live, server.cloned()) {
                let agent = &project.agents[index];
                let make = fresh_pass(
                    server,
                    owner,
                    agent.role.clone(),
                    request.provider,
                    project_config,
                );
                // If even a fresh token fails, replace just the instructions.
                // Keep the card brief, interruption, notes and mail intact.
                let mut block = request.prompt.clone();
                let text = prompts::preamble(project, agent);
                block.replace_range(opening, &format!("{UPDATED}\n{text}{NO_TOOLS}"));
                live.set_fresh(make, block);
            }
            let live_connected = live.as_ref().is_some_and(|l| l.connected() == Some(true));
            #[cfg(test)]
            let waits_for = earlier.len();
            let events = match live {
                Some(live) => {
                    use iced::futures::StreamExt;
                    session::turn(live, request, allowed, bind, run_tree, earlier).boxed()
                }
                None => {
                    use iced::futures::StreamExt;
                    runner::tree::after(earlier, move || runner::run(request, run_tree)).boxed()
                }
            };
            let (task, handle) =
                Task::run(events, move |event| Message::Run(pi, id, number, event)).abortable();
            project.agents[index].unsent = Some((notes, mail));
            // A worker's folder as the turn starts, to list what it changed.
            self.turn_starts.remove(&(pi, id));
            if let Role::Worker { .. } = project.agents[index].role {
                let folder = project.agents[index].cwd.clone();
                tasks.push(Task::perform(changes::start(folder), move |start| {
                    Message::TurnBegan(pi, id, number, start)
                }));
            }
            self.turns.insert(
                (pi, id),
                Turn {
                    number,
                    handle,
                    tree,
                    instructions,
                    pass,
                    tools,
                    retire_live: false,
                    discard_chat: card.is_some_and(|id| !project.open_threads.contains(&id)),
                    live: used_live,
                    connected: live_connected,
                    used: Vec::new(),
                    answers: HashMap::new(),
                    sent: Instant::now(),
                    answered: false,
                    resumed,
                    output: false,
                    empty: false,
                    chat: brief,
                    general,
                    #[cfg(test)]
                    prompt: said_prompt,
                    requested_spec,
                    #[cfg(test)]
                    waits_for,
                },
            );
            tasks.push(task);
        }
        project.refresh_cards();
        // The inbox was emptied into prompts; keep them until the tools answer.
        if !tasks.is_empty() {
            self.save();
        }
        Task::batch(tasks)
    }

    /// Codex does not say which servers connected: it has our tools once it
    /// asked for them. Claude Code says so itself.
    fn sync_connected(&mut self, key: (usize, AgentId)) {
        let Some(turn) = self.turns.get_mut(&key) else {
            return;
        };
        if !turn.connected
            && turn.requested_spec.provider == Provider::Codex
            && let Some(server) = &self.mcp
        {
            // A fast turn can already be unbound when its text reaches the UI.
            turn.connected |= self.lives.get(&key).and_then(session::Live::connected) == Some(true)
                || server.listed(mcp::Owner {
                    project: key.0,
                    agent: key.1,
                    turn: turn.number,
                });
        }
    }

    fn on_run(&mut self, pi: usize, id: AgentId, number: u64, event: RunEvent) -> Task<Message> {
        self.sync_connected((pi, id));
        // Events of a stopped turn can still arrive. They must not touch the
        // turn that runs now.
        let Some(turn) = self.turns.get_mut(&(pi, id)) else {
            return Task::none();
        };
        if turn.number != number {
            return Task::none();
        }
        // Any event is a sign of life; a tool call stays open until its result.
        let now = Instant::now();
        self.watch.heard((pi, id), number, now);
        if let RunEvent::Row(row) = &event {
            for block in &row.blocks {
                match block {
                    stream::Block::ToolCall { .. } => {
                        self.watch.tool((pi, id), number, &row.id, true, now)
                    }
                    stream::Block::ToolResult(_) => {
                        self.watch.tool((pi, id), number, &row.id, false, now)
                    }
                    stream::Block::Text(_) => {}
                }
            }
        }
        match &event {
            RunEvent::Empty => {
                turn.empty = true;
                // The resend must reach a fresh process, not this one that
                // dropped the prompt. Not a Stop: no mark.
                end_live(&mut self.lives, &mut self.ending, (pi, id), false);
            }
            RunEvent::Text(_) | RunEvent::Tool(_) | RunEvent::Row(_) => turn.output = true,
            _ => {}
        }
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        // The session line is not output: it comes before the model answers.
        if matches!(
            event,
            RunEvent::Delta(_) | RunEvent::Text(_) | RunEvent::Tool(_) | RunEvent::Row(_)
        ) && !std::mem::replace(&mut turn.answered, true)
            && let Some(card) = project.cards.iter_mut().find(|c| c.worker == id)
        {
            card.metrics.answered(turn.sent.elapsed());
        }
        let Some(agent) = project.agent_mut(id) else {
            return Task::none();
        };
        agent.heard = model::now();
        heartbeat::clear_quiet(agent);
        match event {
            RunEvent::Usage {
                tokens,
                running_total,
            } => {
                if let Role::Worker { card, .. } = agent.role
                    && let Some(card) = project.cards.iter_mut().find(|c| c.id == card)
                {
                    card.metrics.used(tokens, running_total);
                }
                Task::none()
            }
            RunEvent::Session(session) => {
                // The tool answered, so it has the prompt.
                let given = turn.instructions.take();
                let new = given.is_some();
                if agent.tool_changed || turn.discard_chat {
                    // A retired card chat or a previous tool cannot be resumed.
                } else if let Some((card, told)) = &turn.chat {
                    // A card thread has its own chat; General keeps its own.
                    let chat = agent.chats.entry(*card).or_default();
                    chat.session = Some(session);
                    chat.told = told.clone();
                    if let Some(version) = given {
                        chat.instructions = version;
                    }
                } else {
                    agent.session = Some(session);
                    agent.primed = true;
                    if let Some(general) = &turn.general {
                        general.received(agent);
                    }
                    if let Some(version) = given {
                        agent.instructions = version;
                    }
                }
                if agent.unsent.take().is_some() || new {
                    self.save();
                }
                Task::none()
            }
            RunEvent::Tools(connected) => {
                if turn.tools {
                    turn.connected = connected;
                    if !connected {
                        // This may precede Session if the fallback lost its token.
                        // Never cache a tools version for a block prompt.
                        turn.instructions = Some(String::new());
                        agent.block_next = true;
                        // A live process whose server is down would stay so
                        // for every turn: it closes after this one.
                        turn.retire_live = true;
                        if turn.live {
                            live_fallback(
                                &mut self.live_off,
                                &mut self.live_lines,
                                (pi, id),
                                "tools did not connect",
                            );
                        }
                        self.notice = Some(format!(
                            "{}: Sugento's tools did not connect; the action block is used.",
                            agent.name
                        ));
                    }
                }
                Task::none()
            }
            RunEvent::Delta(piece) => {
                agent.live.push_str(&piece);
                Task::none()
            }
            RunEvent::Text(text) => {
                agent.live.clear();
                agent.turn_text.push_str(&text);
                agent.turn_text.push('\n');
                let clean = actions::strip(&text);
                let connected = turn.connected;
                let chips = actions::chips(&text, |a| by_block(connected, a));
                if !clean.is_empty() || !chips.is_empty() {
                    let reply_to = agent.answering();
                    agent.push(Who::Agent, clean);
                    let thread = agent.turn_thread;
                    if let Some(entry) = agent.transcript.last_mut() {
                        entry.thread = thread;
                        entry.chips = chips;
                        entry.reply_to = reply_to;
                    }
                }
                if agent.activity != "Thinking" {
                    agent.activity = "Thinking".to_owned();
                    agent.activity_at = agent.heard;
                }
                // Steps show while the agent works. The end of the turn does
                // them again, in order, and reports what was refused.
                for action in actions::parse(&text).0 {
                    if !by_block(connected, &action) {
                        continue;
                    }
                    let _ = card_design::apply(project, id, &action);
                    self.steps_dirty = true;
                }
                let Some(agent) = project.agent_mut(id) else {
                    return Task::none();
                };
                // Save its actions at once; they are carried out when the turn ends.
                let mut calls = actions::parse_calls(&agent.turn_text).0;
                calls.retain(|(_, action)| by_block(connected, action));
                let stored = agent.outbox.store(calls);
                project.refresh_cards();
                if stored {
                    self.save();
                }
                Task::none()
            }
            RunEvent::Tool(line) => {
                agent.live.clear();
                let stage = stage::of(&line);
                if stage != stage::Stage::Other {
                    agent.stage = stage;
                }
                agent.activity = card_design::tool_line(line);
                agent.activity_at = agent.heard;
                agent.push(Who::Tool, agent.activity.clone());
                project.refresh_cards();
                Task::none()
            }
            RunEvent::Row(row) => {
                stream::add(&mut agent.rows, row);
                Task::none()
            }
            // Read with the end of the turn.
            RunEvent::Empty => Task::none(),
            RunEvent::Finished { error } => {
                let was_resent = std::mem::take(&mut agent.resume.resent);
                agent.busy = false;
                // The next reply is not about the card of this one, unless
                // mail is already waiting for the turn that follows.
                if agent.inbox.is_empty() && agent.notes.is_empty() {
                    agent.reply_thread = model::Thread::General;
                }
                agent.in_flight = false;
                agent.turn_ended = model::now();
                agent.rows.clear();
                agent.live.clear();
                agent.activity.clear();
                agent.activity_at = 0;
                agent.stage = stage::Stage::Other;
                let mut text = std::mem::take(&mut agent.turn_text);
                let failed = error.is_some();
                // A failed turn closes the live process; the next message
                // resumes the session. Not a Stop: no mark is set.
                // The process is gone or cannot be used: it did not start,
                // died, or was closed. Read before it is closed here.
                let gone = self.lives.get(&(pi, id)).is_some_and(|l| l.is_over());
                if failed || gone {
                    end_live(&mut self.lives, &mut self.ending, (pi, id), false);
                }
                // Only a process that is gone sends this agent to one process
                // per message. A failed turn of a healthy process (a usage
                // limit, an overloaded API) does not. A Stop never gets here:
                // its turn is gone.
                if gone && turn.live {
                    let why = error.as_deref().unwrap_or("the process ended");
                    live_fallback(&mut self.live_off, &mut self.live_lines, (pi, id), why);
                }
                let mut broke = None;
                let role = agent.role.clone();
                // Session can precede a crash, a limit or a dropped prompt.
                // The retry must not depend on the rejected turn's brief.
                let empty = turn.empty && turn.resumed && !turn.output;
                if (failed || empty)
                    && let Some((card, _)) = &turn.chat
                    && let Some(chat) = agent.chats.get_mut(card)
                {
                    chat.told = Default::default();
                }
                if let Some(general) = &turn.general {
                    general.finish(agent, empty || (failed && !turn.answered));
                }
                let unsent = agent.unsent.take();
                let turn = self.turns.remove(&(pi, id));
                if turn
                    .as_ref()
                    .is_some_and(|t| t.retire_live || t.discard_chat)
                {
                    end_live(&mut self.lives, &mut self.ending, (pi, id), false);
                }
                let connected = turn.as_ref().is_some_and(|t| t.connected);
                let used = turn.map(|t| t.used).unwrap_or_default();
                if let Some(error) = error {
                    if resume::failed(project, id, &error) {
                        // The retry asks for these again.
                        text.clear();
                        if let Some(agent) = project.agent_mut(id) {
                            agent.outbox.clear();
                        }
                    } else if let Some(agent) = project.agent_mut(id) {
                        question::cancel(agent);
                        agent.needs_user = false;
                        if error == session::NOT_STARTED {
                            agent.push(
                                Who::System,
                                "Not started yet: it is paused. Write to it to start it.",
                            );
                        } else {
                            agent.push(Who::System, format!("The turn failed: {error}"));
                        }
                        broke = Some(error.clone());
                        agent.error = error;
                        // The tool never got the prompt: a retry sends it again.
                        if let Some((notes, mail)) = unsent {
                            agent.notes.extend(notes.into_iter().chain(mail));
                        }
                    }
                } else {
                    resume::succeeded(project, id);
                    // A resumed chat dropped the prompt: send it once more.
                    if empty && !was_resent && resume::resend(project, id) {
                        // The same turn again: its reply stays in its thread.
                        if let Some(agent) = project.agent_mut(id) {
                            agent.reply_thread = agent.turn_thread;
                        }
                        if let Role::Worker { card, .. } = role
                            && let Some(card) = project.cards.iter_mut().find(|c| c.id == card)
                        {
                            card.metrics.resent();
                        }
                    } else if empty
                        && was_resent
                        && let Some(agent) = project.agent_mut(id)
                    {
                        agent.push(Who::System, EMPTY_TWICE);
                    }
                }
                let (mut calls, problems) = actions::parse_calls(&text);
                // Left undone because the turn had tools, and not done
                // through them either: wake the agent to use them.
                let missed = calls.iter().any(|(_, action)| {
                    !by_block(connected, action) && !used.iter().any(|u| did(u, action))
                });
                calls.retain(|(_, action)| by_block(connected, action));
                if !missed {
                    self.nudged.remove(&(pi, id));
                } else {
                    let wake = broke.is_none() && self.nudged.insert((pi, id));
                    agent_note(project, id, NOT_BY_BLOCK);
                    if wake && let Some(agent) = project.agent_mut(id) {
                        agent.inbox.extend(agent.notes.pop());
                    }
                }
                // Showing steps or a status line is no last word.
                let silent = broke.is_none()
                    && used.iter().all(card_design::is_step)
                    && calls.iter().all(|(_, a)| card_design::is_step(a))
                    && problems.is_empty();
                for problem in problems {
                    agent_note(project, id, &problem);
                }
                // Taken here and saved by `after_change` below, with their effects.
                let found = match self.state.projects[pi].agent_mut(id) {
                    Some(agent) => {
                        agent.silent = silent;
                        agent.outbox.store(calls);
                        agent.outbox.take()
                    }
                    None => Vec::new(),
                };
                // A card action done through a tool is not tried again.
                let (skipped, found): (Vec<_>, Vec<_>) = found
                    .into_iter()
                    .partition(|action| used.iter().any(|u| did(u, action)));
                if let Some(line) = dropped(&skipped) {
                    agent_note(&mut self.state.projects[pi], id, &line);
                }
                let mut tasks = self.apply_actions(pi, id, found);
                // A worker may just have opened a pull request: look right away.
                if let Role::Worker { repo, card } = role {
                    // Mail or a question means the attempt goes on.
                    let over = self.state.projects[pi]
                        .agent(id)
                        .is_some_and(|a| a.inbox.is_empty() && !a.needs_user);
                    if let Some(why) = broke
                        .as_deref()
                        .filter(|why| over && *why != session::NOT_STARTED)
                    {
                        self.attempt_failed(pi, card, why);
                    }
                    // A worker that reported completion need not hold a live
                    // slot (and its process tree) until the idle sweep.
                    if self.state.projects[pi]
                        .cards
                        .iter()
                        .any(|c| c.id == card && (c.is_finished() || c.is_over()))
                    {
                        end_live(&mut self.lives, &mut self.ending, (pi, id), false);
                    }
                    tasks.push(self.poll_repo(pi, repo));
                    tasks.push(self.turn_changes(pi, id, number));
                }
                // A good turn lets held messages go, through the same path as
                // a typed one. After a failed turn they wait for Resume, and
                // after a stop nothing gets here.
                // A finished task's cards are dropped first, never sent.
                self.drop_moot_held(pi);
                let project = &mut self.state.projects[pi];
                let mut release = Vec::new();
                if let Some(agent) = project.agent_mut(id) {
                    if failed {
                        agent.hold_paused = true;
                    }
                    // The resend carries exactly the first turn's messages.
                    if !agent.stopped_by_user && !agent.busy && !agent.resume.resent {
                        release = if !failed && broke.is_none() && !agent.hold_paused {
                            agent.unhold_all()
                        } else {
                            // A plain message queued behind the turn goes out
                            // whatever happened to it; cards the user held
                            // wait for Resume.
                            agent.unqueue()
                        };
                    }
                }
                for card in release {
                    self.put_held(pi, id, card);
                }
                tasks.push(self.after_change(pi));
                Task::batch(tasks)
            }
        }
    }

    /// Carries out what an agent asked for at the end of its turn. What is
    /// refused is said in its chat and in its next turn.
    fn apply_actions(
        &mut self,
        pi: usize,
        from: AgentId,
        found: Vec<Action>,
    ) -> Vec<Task<Message>> {
        let mut tasks = Vec::new();
        for action in found {
            // Asked again for each action: who the sender is comes from the app.
            let Some(caller) = Caller::of(pi, &self.state.projects[pi], from) else {
                break;
            };
            match self.apply_action(&caller, action) {
                Ok(Applied(task, said)) => {
                    tasks.extend(task);
                    // One line to the sender, for its next turn.
                    if let Some(said) = said {
                        agent_note(&mut self.state.projects[pi], from, said);
                    }
                }
                Err(refused) => {
                    let project = &mut self.state.projects[pi];
                    agent_note(project, from, &refused.why);
                    if refused.wake
                        && let Some(agent) = project.agent_mut(from)
                    {
                        agent.inbox.extend(agent.notes.pop());
                    }
                }
            }
        }
        tasks
    }

    /// The one way an action is carried out: done, or refused with a reason.
    fn apply_action(&mut self, caller: &Caller, action: Action) -> Result<Applied, Refused> {
        let (pi, from) = (caller.project, caller.agent);
        let project = &mut self.state.projects[pi];
        let sender = project.agent(from).ok_or("Unknown agent.")?;
        // The user's Stop or Cancel wins over anything the agent wrote.
        if sender.stopped_by_user {
            return Err("The user stopped you, so nothing was done.".into());
        }
        let from_name = sender.name.clone();
        let role = &caller.role;
        roles::may(role, Verb::of(&action))?;
        let mut said: Option<&'static str> = None;
        match action {
            Action::Tell { to, text, now } => {
                if to.trim().eq_ignore_ascii_case("user") {
                    ask_user(project, from, &text, Vec::new());
                    return Ok(Applied(None, None));
                }
                let target = project
                    .resolve(&to)
                    .filter(|&target| target != from)
                    .and_then(|target| project.agent(target));
                let Some(agent) = target else {
                    let note = gone_note(project, &to).unwrap_or_else(|| {
                        let known = project.addresses();
                        format!("There is no agent `{to}`. Addresses: {known}.")
                    });
                    return Err(note.into());
                };
                let target = agent.id;
                let target_role = agent.role.clone();
                roles::may_send(role, &agent.role)?;
                if project.ended(agent) {
                    return Err(format!("`{to}` has ended; use `reopen_card` first.").into());
                }
                if project.archived(agent) {
                    return Err(format!("`{to}` is closed: its folder was removed.").into());
                }
                if let Role::Worker { card, .. } = agent.role
                    && queue::broken_card(project, card)
                {
                    return Err(format!(
                        "`{to}` failed too often. Only the user can try it again."
                    )
                    .into());
                }
                if *role == Role::Chief {
                    column_actions::answered(project, target);
                }
                let reply_to = answers(project, from, target);
                let own_lead = project.parent_of(from) == Some(target);
                let task = match *role {
                    Role::Worker { card, .. } => project.cards.iter().find(|c| c.id == card),
                    _ => None,
                };
                // spawn_worker delivers the assignment as the first mail.
                // Keep its reply link, but only a later message from the
                // lead makes a routine update an answer that needs a turn.
                let assignment = project.agent(from).and_then(|worker| {
                    let first = worker.transcript.first()?;
                    (first.id == 1 && first.text.strip_prefix(&task?.title)?.starts_with("\n\n"))
                        .then_some(first.mail?)
                });
                let mail = route::Mail::Tell {
                    text: &text,
                    answers: reply_to.is_some() && reply_to != assignment,
                    tracked: task
                        .filter(|card| !now && !card.is_over())
                        .and_then(|card| card.pr.as_ref())
                        .filter(|pr| pr.state == "OPEN")
                        .map(|pr| pr.number),
                };
                let routed = route::route(role, &target_role, own_lead, mail);
                if routed == Route::Quiet {
                    project.deliver_quiet(target, &from_name, &text, reply_to);
                } else if routed == Route::Cut {
                    // Read first when the step ends, if it can't be cut.
                    project.deliver_question(target, &from_name, &text, reply_to);
                } else {
                    project.deliver_reply(target, &from_name, &text, reply_to);
                }
                // It now waits for the one it reports to.
                if own_lead && let Some(agent) = project.agent_mut(from) {
                    agent.reported = true;
                }
                self.note_pulse(pi, from, target);
                // Marked urgent by the sender: a busy target is cut now and
                // starts on the message as its next turn. Only downward (the
                // orchestrator to anyone, a lead to its own workers), and only
                // when the target has a live turn to cut; otherwise it is a
                // normal tell and waits for the end of its running turn.
                // A worker's question to a lead is urgent by itself: it cuts
                // the busy lead like a message from the user does.
                let asks = routed == Route::Cut;
                if now || asks {
                    let cut = (asks || sends_down(role, &target_role))
                        && self.cut_for_mail(pi, target, asks.then_some(route::Pause::Question));
                    said = match (cut, asks) {
                        (true, true) => Some(
                            "interrupted: your question cut its running step; it reads it next.",
                        ),
                        (true, false) => Some(
                            "interrupted: its running step was cut; it reads your message next.",
                        ),
                        // Not busy, or its step could not be cut: it reads the
                        // question as its next turn, as any message.
                        (false, true) if !now => None,
                        (false, true) => Some(
                            "queued: its running step could not be cut; it reads your question when the step ends.",
                        ),
                        (false, false) => Some(
                            "queued: `now` only cuts a running live step, from the orchestrator or from a lead to its own workers; it reads your message when its step ends.",
                        ),
                    };
                }
            }
            Action::Report { text } => {
                if let Role::Worker { card, .. } = *role
                    && queue::stale(project, card)
                {
                    return Err(OLD_ATTEMPT.into());
                }
                let parent = project
                    .parent_of(from)
                    .ok_or("There is nobody to report to.")?;
                let reply_to = answers(project, from, parent);
                project.deliver_reply(parent, &from_name, &text, reply_to);
                route_to_card(project, parent, &text);
                if let Some(agent) = project.agent_mut(from) {
                    agent.reported = true;
                }
                // A worker's report is the end of its task.
                if let Role::Worker { card, .. } = *role
                    && let Some(card) = project.cards.iter_mut().find(|c| c.id == card)
                {
                    card.finished = Some(true);
                }
                self.note_pulse(pi, from, parent);
            }
            Action::AskUser { text, options } => {
                // Cleaned first: what is left is what the user sees.
                let shown = plain(&text);
                question::fits(&shown, &options)?;
                if let Some(agent) = project.agent(from) {
                    question::allowed(agent, &shown, model::now())?;
                }
                ask_user(project, from, &text, options);
                route_to_card(project, from, &shown);
            }
            Action::Suggest { text } => {
                let agent = project.agent_mut(from).ok_or("Unknown agent.")?;
                let one_line: String = card_design::clean(&text).chars().take(200).collect();
                agent.suggestion = (!one_line.is_empty()).then_some((agent.turn_thread, one_line));
            }
            Action::StatusReport(report) => {
                let agent = project.agent_mut(from).ok_or("Unknown agent.")?;
                status_card::add(agent, report, model::now())?;
            }
            Action::AddRepo {
                name,
                folder,
                why,
                github,
            } => {
                let github = match github.as_deref().map(str::trim) {
                    None | Some("") => false,
                    Some(g) if g.eq_ignore_ascii_case("none") => false,
                    Some(g) if g.eq_ignore_ascii_case("private") => true,
                    Some(_) => {
                        return Err(repo_refused("`github` is `none` or `private`").into());
                    }
                };
                let name = name.trim().to_owned();
                let folder = folder.unwrap_or_else(|| name.clone());
                let why = add_repo::tidy_why(&why);
                let request = add_repo::Request {
                    name,
                    folder,
                    why,
                    github,
                };
                self.request_repo(pi, from, request)?;
            }
            Action::Done { summary } => {
                let Role::Worker { card, .. } = *role else {
                    return Err("Only workers use `done`.".into());
                };
                if queue::stale(project, card) {
                    return Err(OLD_ATTEMPT.into());
                }
                let item = project
                    .cards
                    .iter_mut()
                    .find(|c| c.id == card)
                    .ok_or("Your task is not on the board any more.")?;
                // Blocks can repeat a completion just like report_done.
                if item.done {
                    return Ok(Applied(None, None));
                }
                item.done = true;
                item.finished = Some(true);
                // A closed PR produces neither a merge nor a NoPr event.
                let closed = item.pr.as_ref().is_some_and(|pr| pr.state == "CLOSED");
                if let Some(parent) = project.parent_of(from) {
                    let text = format!("Task finished. {summary}");
                    let reply_to = answers(project, from, parent);
                    // Routine news: the app takes the pull request from here
                    // and wakes the lead when it merges, fails or is missing.
                    let lead = project.agent(parent).map(|a| a.role.clone());
                    let mail = route::Mail::Done { summary: &summary };
                    let routed = lead.map(|lead| route::route(role, &lead, true, mail));
                    if routed == Some(Route::Quiet) && !closed {
                        project.deliver_quiet(parent, &from_name, &text, reply_to);
                    } else if routed == Some(Route::Cut) {
                        project.deliver_question(parent, &from_name, &text, reply_to);
                        self.cut_for_mail(pi, parent, Some(route::Pause::Question));
                    } else {
                        project.deliver_reply(parent, &from_name, &text, reply_to);
                    }
                }
            }
            Action::Spawn {
                title,
                task,
                branch,
                model,
                issue,
            } => {
                let Role::Lead { repo } = *role else {
                    return Err("Only team leads can start workers.".into());
                };
                if project.repos.get(repo).is_none() {
                    return Err("Your repo is not in this project.".into());
                }
                if let Some(note) = issue.and_then(|n| queue::broken_note(project, repo, n)) {
                    return Err(note.into());
                }
                if let Some(note) = issue.and_then(|n| queue::spawn_refusal(project, repo, n)) {
                    return Err(note.into());
                }
                let task =
                    self.start_worker(pi, from, repo, title, task, branch, model, issue, None);
                return Ok(Applied(Some(task), None));
            }
            Action::Queue {
                title,
                task,
                issue,
                branch,
                model,
                files,
                after,
            } => {
                let Role::Lead { repo } = *role else {
                    return Err("Only team leads can queue tasks.".into());
                };
                let item = queue::Item {
                    repo,
                    issue,
                    title: card_design::clean(&title),
                    task,
                    branch,
                    model,
                    files,
                    after,
                    ..Default::default()
                };
                queue::add(project, item)?;
            }
            Action::FinishCard {
                card,
                outcome,
                column,
                summary,
            } => {
                let column = column.as_deref();
                let worker = card_tools::finish(project, from, card, outcome, column, &summary)?;
                thread_brief::decide(project, card, &format!("ended: {summary}"));
                // A cancelled card's folder goes at once, but only a clean,
                // fully pushed one; the check is made when it goes.
                let tidy = (outcome == card_tools::Outcome::Cancelled && !self.demo)
                    .then(|| {
                        let found = project.cards.iter().find(|c| c.id == card)?;
                        Some(Tidy {
                            repo: project.repos.get(found.repo)?.path.clone(),
                            worktree: found.worktree.clone(),
                            branch: found.branch.clone(),
                            title: found.title.clone(),
                            why: TidyWhy::Cancelled,
                            pr: None,
                            seed_running: false,
                            seed_off: project.repos.get(found.repo)?.seed_off,
                            seed_list: project.repos.get(found.repo)?.seed_folders.clone(),
                        })
                    })
                    .flatten();
                self.halt(pi, worker, Halt::App);
                self.reviews.abort(pi, card);
                if let Some(tidy) = tidy {
                    return Ok(Applied(Some(self.start_tidy(pi, worker, card, tidy)), None));
                }
            }
            Action::ReopenCard {
                card,
                column,
                reason,
            } => {
                // Its folder is being checked for removal right now.
                let folder = project.cards.iter().find(|c| c.id == card);
                if folder.is_some_and(|c| self.tidying.contains(&c.worktree)) {
                    return Err(
                        "Its folder is being removed right now; reopen it again in a moment."
                            .to_owned()
                            .into(),
                    );
                }
                card_tools::reopen(project, from, card, column.as_deref(), &reason)?;
            }
            Action::MoveCard {
                card,
                column,
                reason,
            } => {
                card_tools::move_card(project, from, card, &column, reason.as_deref())?;
            }
            Action::MoveToThread { card } => {
                let entry = project
                    .agent(from)
                    .and_then(|a| a.turn_user_entry)
                    .ok_or("This turn was not started by a message of the user, so there is nothing to move. Only an answer to the user can move to a card's thread.")?;
                project.move_talk(from, entry, card)?;
            }
            Action::NoteDecision { card, text } => {
                // By default the decision is about the thread's own card.
                let card = card.or_else(|| match project.agent(from)?.cut_thread {
                    model::Thread::Card(card) => {
                        project.cards.iter().any(|c| c.id == card).then_some(card)
                    }
                    model::Thread::General => None,
                });
                let before = thread_brief::Shared::of(project);
                // A retried answer may note what the earlier one did.
                let again = project.agent(from).is_some_and(retry::retried_turn);
                thread_brief::note_from(project, card, &text, again)?;
                self.knows_own_brief(pi, from, &before);
            }
            Action::SetGoal { text } => {
                if sender.goal_edited {
                    return Err(
                        "The user changed the goal during this turn. Their edit stands.".into(),
                    );
                }
                let before = thread_brief::Shared::of(project);
                thread_brief::set_goal(project, &text);
                self.knows_own_brief(pi, from, &before);
            }
            Action::RequestReview { card } => {
                return Ok(Applied(Some(self.request_review(pi, from, card)?), None));
            }
            action @ (Action::SubIssue { .. } | Action::SetLabels { .. }) => {
                let Role::Lead { repo } = *role else {
                    return Err("Only team leads organise issues and labels.".into());
                };
                if self.demo {
                    return Err("There is no GitHub in the demo.".into());
                }
                let job = match tracker::Job::of(&action) {
                    Some(job) => job?,
                    None => return Err("Unknown issue action.".into()),
                };
                let target = project
                    .repos
                    .get(repo)
                    .ok_or("Your repo is not in this project.")?;
                let gh = tracker::RealGh::new(target)?;
                let key = project.key;
                let task = Task::perform(tracker::run(gh, job), move |result| {
                    Message::Tracker(key, from, result)
                });
                return Ok(Applied(
                    Some(task),
                    Some("sent to GitHub; you hear back when a new issue is made or it fails."),
                ));
            }
            action @ (Action::SetSteps { .. }
            | Action::UpdateStep { .. }
            | Action::SetBadges { .. }
            | Action::SetFields { .. }
            | Action::SetLinks { .. }
            | Action::SetStatusLine { .. }
            | Action::SetProgress(..)
            | Action::SetNote(..)
            | Action::SetEmoji(..)
            | Action::SetAccent(..)) => {
                card_design::apply(project, from, &action)?;
                if matches!(action, Action::SetSteps { .. } | Action::UpdateStep { .. }) {
                    self.steps_dirty = true;
                }
            }
            // A user who does not code must not read "PR" on the board.
            Action::SetColumns { columns } => {
                if let Err(why) = {
                    let plain = project.profile == model::Profile::NotCoder;
                    column_actions::set(project, &columns, plain)
                } {
                    // On an empty board nothing else would make it try again.
                    let wake = project.columns.is_empty();
                    let mut why = format!("`set_columns` was refused: {why}");
                    if let Some(made) = column_actions::refused_set(project) {
                        column_actions::tell_leads(project);
                        why = format!("{why} {made}");
                    }
                    return Err(Refused { why, wake });
                }
                column_actions::tell_leads(project);
            }
            Action::AddColumn { column, after } => {
                column_actions::add(
                    project,
                    &column,
                    after.as_deref(),
                    project.profile == model::Profile::NotCoder,
                )
                .map_err(|why| format!("`add_column` was refused: {why}"))?;
                column_actions::tell_leads(project);
            }
            Action::RenameColumn {
                column,
                name,
                meaning,
            } => {
                column_actions::rename(
                    project,
                    &column,
                    &name,
                    meaning.as_deref(),
                    project.profile == model::Profile::NotCoder,
                )
                .map_err(|why| format!("`rename_column` was refused: {why}"))?;
                column_actions::tell_leads(project);
            }
            Action::MoveColumn { column, after } => {
                column_actions::move_to(project, &column, after.as_deref())
                    .map_err(|why| format!("`move_column` was refused: {why}"))?;
                column_actions::tell_leads(project);
            }
            Action::SuggestColumn { spec, why } => {
                let chief = project
                    .chief()
                    .map(|a| a.id)
                    .ok_or("There is no orchestrator.")?;
                let plain = project.profile == model::Profile::NotCoder;
                let mail = column_actions::suggest(project, from, &spec, &why, plain)
                    .map_err(|why| format!("`suggest_column` was refused: {why}"))?;
                project.deliver(chief, &from_name, &mail);
                self.note_pulse(pi, from, chief);
            }
            Action::RemoveColumn { column } => {
                column_actions::remove(project, &column)
                    .map_err(|why| format!("`remove_column` was refused: {why}"))?;
                column_actions::tell_leads(project);
            }
        }
        Ok(Applied(None, said))
    }

    /// The chat that wrote a decision or the goal is not told it back: what
    /// its running turn and its saved chat heard moves past its own change.
    fn knows_own_brief(&mut self, pi: usize, from: AgentId, before: &thread_brief::Shared) {
        let project = &mut self.state.projects[pi];
        let now = thread_brief::Shared::of(project);
        if let Some(turn) = self.turns.get_mut(&(pi, from)) {
            if let Some((_, told)) = &mut turn.chat {
                thread_brief::knows(told, before, &now);
            }
            if let Some(general) = &mut turn.general {
                general.knows(before, &now);
            }
        }
        let Some(agent) = project.agent_mut(from) else {
            return;
        };
        // A move or a queued user message can redirect the reply. Only
        // the chat that received this prompt knows what it wrote.
        match agent.cut_thread {
            model::Thread::Card(card) => {
                if let Some(chat) = agent.chats.get_mut(&card)
                    && !chat.told.card.is_empty()
                {
                    thread_brief::knows(&mut chat.told, before, &now);
                }
            }
            model::Thread::General => thread_brief::general_knows(agent, before, &now),
        }
    }

    /// The orchestrator asked for a new repo: in `Ask me` the user approves
    /// it first, in Autopilot it is made at once.
    fn request_repo(
        &mut self,
        pi: usize,
        chief: AgentId,
        request: add_repo::Request,
    ) -> Result<(), Refused> {
        let project = &mut self.state.projects[pi];
        let path = plan_repo(project, &request).map_err(|why| repo_refused(&why))?;
        // Autopilot makes GitHub repos without a click only a few at a time;
        // past that the user is asked.
        let capped = request.github
            && (self.github_running > 0 || self.github_auto >= add_repo::MAX_AUTO_GITHUB);
        if project.mode == model::Mode::Autopilot && !capped {
            return self
                .create_repo(pi, chief, &request, true)
                .map_err(|why| Refused {
                    why: repo_refused(&why),
                    // Wake it: it was not asked, so it has no other news.
                    wake: true,
                });
        }
        let waiting = project.agent(chief).is_some_and(|agent| {
            question::pending(agent).is_some_and(|(entry, _)| entry.repo_line.is_some())
        });
        if waiting {
            let why = "another repo is waiting for the user's approval; ask for one at a time";
            return Err(repo_refused(why).into());
        }
        if request.github {
            // The card names the account, which only `gh` knows.
            let key = project.key;
            let (gh, events) = (self.gh.clone(), self.repo_events.0.clone());
            let folder = path.parent().map(Path::to_path_buf).unwrap_or(path);
            std::thread::spawn(move || {
                let account = add_repo::account(&gh, &folder);
                let _ = events.send(add_repo::Event::Account {
                    project: key,
                    chief,
                    request,
                    account,
                });
            });
            return Ok(());
        }
        self.repo_card(pi, chief, request, &path, None);
        Ok(())
    }

    /// The approval card of a new repo.
    fn repo_card(
        &mut self,
        pi: usize,
        chief: AgentId,
        mut request: add_repo::Request,
        path: &Path,
        account: Option<Result<String, String>>,
    ) {
        let project = &mut self.state.projects[pi];
        let mut text = format!(
            "May I create the repo `{}` in the new folder {}?",
            request.name,
            path.display()
        );
        let why = add_repo::tidy_why(&request.why);
        if !why.is_empty() {
            text = format!("{text} {why}");
        }
        if request.github {
            match account {
                Some(Ok(account)) => {
                    text = format!(
                        "{text} This also creates a PRIVATE GitHub repo named {} under {account}.",
                        request.folder
                    );
                }
                _ => {
                    request.github = false;
                    text = format!(
                        "{text} The GitHub account could not be read, so no GitHub repo will be created."
                    );
                }
            }
        }
        let options = add_repo::OPTIONS.map(str::to_owned).to_vec();
        ask_user(project, chief, &text, options);
        if let Some(entry) = project
            .agent_mut(chief)
            .and_then(|a| a.transcript.last_mut())
        {
            entry.repo_line = Some(add_repo::RepoLine::Asked(request));
        }
    }

    /// Picks up what the GitHub threads found.
    fn take_repo_events(&mut self) -> Task<Message> {
        let mut changed = Vec::new();
        while let Ok(event) = self.repo_events.1.try_recv() {
            match event {
                add_repo::Event::Account {
                    project: key,
                    chief,
                    request,
                    account,
                } => {
                    let Some(pi) = self.state.projects.iter().position(|p| p.key == key) else {
                        continue;
                    };
                    let project = &self.state.projects[pi];
                    // Checked again: things may have changed meanwhile.
                    let planned = plan_repo(project, &request).and_then(|path| {
                        let waiting = project.agent(chief).is_some_and(|agent| {
                            question::pending(agent).is_some_and(|(e, _)| e.repo_line.is_some())
                        });
                        if waiting {
                            return Err("another repo is waiting for the user's approval".into());
                        }
                        Ok(path)
                    });
                    match planned {
                        Ok(path) => self.repo_card(pi, chief, request, &path, Some(account)),
                        Err(why) => self.tell_repo_refused(pi, chief, &why),
                    }
                    changed.push(pi);
                }
                add_repo::Event::Created {
                    project: key,
                    chief,
                    request,
                    auto,
                    path,
                    result,
                } => {
                    // Handled now (adopted or not): no start has to look again.
                    if let Some(dir) = store::folder() {
                        let path = path.clone();
                        std::thread::spawn(move || add_repo::clear_pending(&dir, &path));
                    }
                    // The project is found by its key: the list may have
                    // changed while the folder was being made.
                    let Some(pi) = self.state.projects.iter().position(|p| p.key == key) else {
                        self.release_github(&request, auto);
                        continue;
                    };
                    let made = result.and_then(|print| {
                        self.repo_created(pi, chief, &request, auto, path, print)
                    });
                    if let Err(why) = made {
                        self.release_github(&request, auto);
                        self.tell_repo_refused(pi, chief, &why);
                    }
                    changed.push(pi);
                }
                add_repo::Event::Published {
                    project: key,
                    chief,
                    lead,
                    name,
                    account,
                    result,
                } => {
                    self.github_running = self.github_running.saturating_sub(1);
                    // By key: the list may have changed while GitHub worked.
                    let Some(pi) = self.state.projects.iter().position(|p| p.key == key) else {
                        continue;
                    };
                    if let (Ok(()), Some(owner)) = (&result, &account) {
                        self.record_github(pi, &lead, &format!("{owner}/{name}"));
                    }
                    let Some(agent) = self
                        .state
                        .projects
                        .get_mut(pi)
                        .and_then(|p| p.agent_mut(chief))
                    else {
                        continue;
                    };
                    // The notice, also in Autopilot where nobody clicked.
                    // Without an owner `gh create` never ran. With one, it may
                    // have made the repo and failed later, on the push.
                    let ran = account.is_some();
                    let owner = account.map_or(String::new(), |a| format!(" under {a}"));
                    let notice = match &result {
                        Ok(()) => format!("Created the PRIVATE GitHub repo {name}{owner}."),
                        Err(_) if ran => format!(
                            "Making the PRIVATE GitHub repo {name}{owner} failed; it may already exist on GitHub, so check there. It is not retried."
                        ),
                        Err(_) => format!("The PRIVATE GitHub repo {name} was not created."),
                    };
                    agent.push(Who::System, notice);
                    let news = match result {
                        Ok(()) => format!(
                            "The private GitHub repo of `{lead}` was made and the first commit pushed (origin)."
                        ),
                        Err(why) if ran => {
                            let reason = if add_repo::timed_out(&why) {
                                "it did not answer in time".to_owned()
                            } else {
                                add_repo::tidy_why(&why)
                            };
                            format!(
                                "Making the private GitHub repo of `{lead}` failed ({reason}). GitHub may already have the repo, so check there before asking again; the local repo stays. It is not retried."
                            )
                        }
                        Err(why) => format!(
                            "The private GitHub repo of `{lead}` was not created ({}); the local repo stays and has no GitHub address. It is not retried.",
                            add_repo::tidy_why(&why)
                        ),
                    };
                    agent.inbox.push_back(format!("[from system] {news}"));
                    changed.push(pi);
                }
            }
        }
        changed.sort_unstable();
        changed.dedup();
        Task::batch(changed.into_iter().map(|pi| self.after_change(pi)))
    }

    /// Gives back the GitHub slot `create_repo` took, when the repo was not made.
    fn release_github(&mut self, request: &add_repo::Request, auto: bool) {
        if request.github {
            self.github_running = self.github_running.saturating_sub(1);
            self.github_auto = self.github_auto.saturating_sub(u8::from(auto));
        }
    }

    /// Tells the orchestrator a repo request was refused and wakes it.
    fn tell_repo_refused(&mut self, pi: usize, chief: AgentId, why: &str) {
        let project = &mut self.state.projects[pi];
        agent_note(project, chief, &repo_refused(why));
        if let Some(agent) = project.agent_mut(chief) {
            agent.inbox.extend(agent.notes.pop());
        }
    }

    /// Makes the folder and the git repo (off the UI thread: it runs git),
    /// and then, in `repo_created`, adds it with its team lead and tells the
    /// user and the orchestrator.
    fn create_repo(
        &mut self,
        pi: usize,
        chief: AgentId,
        request: &add_repo::Request,
        auto: bool,
    ) -> Result<(), String> {
        let project = &self.state.projects[pi];
        // Checked again: things may have changed while the user decided.
        let path = plan_repo(project, request)?;
        // The GitHub slot is taken now, not when the folder is ready: a
        // second request must see it at once (given back if the work fails).
        let key = project.key;
        if request.github {
            self.github_running += 1;
            self.github_auto += u8::from(auto);
        }
        let project = &self.state.projects[pi];
        let (name, events, request) = (
            project.name.clone(),
            self.repo_events.0.clone(),
            request.clone(),
        );
        // Written before the folder exists, so a close in the middle is found
        // at the next start (`recover_repos`).
        let dir = store::folder();
        std::thread::spawn(move || {
            let mut pending = add_repo::Pending {
                project: key,
                name: name.clone(),
                repo: request.name.clone(),
                path: path.clone(),
                print: None,
                run: std::process::id(),
            };
            if let Some(dir) = &dir {
                add_repo::note_pending(dir, pending.clone());
            }
            let result = add_repo::create(&path, &name);
            if let Some(dir) = &dir {
                match &result {
                    Ok(print) => {
                        pending.print = Some(*print);
                        add_repo::note_pending(dir, pending);
                    }
                    Err(_) => add_repo::clear_pending(dir, &path),
                }
            }
            let _ = events.send(add_repo::Event::Created {
                project: key,
                chief,
                request,
                auto,
                path,
                result,
            });
        });
        Ok(())
    }

    /// The folder and git repo are made: adds the repo with its team lead.
    fn repo_created(
        &mut self,
        pi: usize,
        chief: AgentId,
        request: &add_repo::Request,
        auto: bool,
        path: PathBuf,
        print: u64,
    ) -> Result<(), String> {
        let project = &mut self.state.projects[pi];
        // A folder the project already has (the start-up recovery may have
        // adopted it first) is never added twice.
        if project.repos.iter().any(|r| r.path == path) {
            return Err(format!(
                "{} is already a repo of this project.",
                path.display()
            ));
        }
        let key = project.key;
        let name = request.name.clone();
        // Just made: it has no origin, so no look at git is needed.
        let (id, lead) = attach_repo(project, name.clone(), path.clone(), Some(String::new()));
        let line = format!("Added repo {name} at {}, team lead {lead}", path.display());
        let remote = if request.github {
            // Off this thread, so a slow network never freezes the app. The
            // local repo stays whatever GitHub says.
            let (gh, push) = (self.gh.clone(), self.push.clone());
            let (events, folder) = (self.repo_events.0.clone(), path.clone());
            let lead = lead.clone();
            std::thread::spawn(move || {
                // Every GitHub repo is shown with its name and owner; without
                // a readable owner nothing is made.
                let name = folder
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let account = add_repo::account(&gh, folder.parent().unwrap_or(&folder));
                let result = match &account {
                    Ok(owner) => add_repo::publish(&gh, &push, &folder, owner),
                    Err(why) => Err(format!("the GitHub account could not be read: {why}")),
                };
                let _ = events.send(add_repo::Event::Published {
                    project: key,
                    chief,
                    lead,
                    name,
                    account: account.ok(),
                    result,
                });
            });
            "It is a new local git repo with one commit. Its private GitHub repo is being made; you will be told how it went."
        } else {
            "It is a new local git repo with one commit and no GitHub address yet."
        };
        let project = &mut self.state.projects[pi];
        if let Some(agent) = project.agent_mut(chief) {
            agent.push(Who::System, line.clone());
            if let Some(entry) = agent.transcript.last_mut() {
                entry.repo_line = Some(add_repo::RepoLine::Added(add_repo::Added {
                    lead: id,
                    path,
                    print,
                    undone: false,
                }));
            }
            agent.inbox.push_back(format!(
                "[from system] {line}. {remote} Brief `{lead}` with `tell`."
            ));
        }
        self.note_pulse(pi, chief, id);
        Ok(())
    }

    /// The Undo button of an added repo. The repo and its lead leave the
    /// project; the folder is deleted only if nothing in it changed.
    fn undo_repo(&mut self, lead: AgentId) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        let project = &self.state.projects[pi];
        let found = project.chief().and_then(|chief| {
            let at = chief.transcript.iter().position(|entry| {
                matches!(&entry.repo_line,
                    Some(add_repo::RepoLine::Added(added)) if added.lead == lead && !added.undone)
            })?;
            match &chief.transcript[at].repo_line {
                Some(add_repo::RepoLine::Added(added)) => Some((chief.id, at, added.clone())),
                _ => None,
            }
        });
        let Some((chief, at, added)) = found else {
            return Task::none();
        };
        let repo = match project.agent(lead).map(|a| &a.role) {
            Some(Role::Lead { repo }) => *repo,
            _ => return Task::none(),
        };
        // Other repos are known by their place in the list, which must not move.
        let blocked = if repo + 1 != project.repos.len() {
            Some("Cannot undo: undo or keep the repos added after this one first.")
        } else if project.cards.iter().any(|c| c.repo == repo) {
            Some("Cannot undo: this repo has tasks. Cancel or dismiss them first.")
        } else {
            None
        };
        if let Some(why) = blocked {
            if let Some(agent) = self.state.projects[pi].agent_mut(chief) {
                agent.push(Who::System, why);
            }
            self.save();
            return Task::none();
        }
        // The user's Undo wins over a running turn.
        self.halt(pi, lead, Halt::App);
        // Its folder can only be removed once its processes are gone.
        let earlier = self.ending_of(pi, lead);
        if !earlier.is_empty() {
            // It stays busy meanwhile, so no new turn starts in its folder.
            let key = self.state.projects[pi].key;
            return Task::perform(runner::tree::ended(earlier), move |()| {
                Message::UndoAfter(key, lead)
            });
        }
        let shared = self.state.projects.iter().enumerate().any(|(other, p)| {
            p.repos
                .iter()
                .enumerate()
                .any(|(index, r)| (other, index) != (pi, repo) && r.path == added.path)
        });
        let project = &mut self.state.projects[pi];
        let gone = project.repos[repo].path == added.path
            && !shared
            && add_repo::remove_if_untouched(&added);
        let name = project.repos.remove(repo).name;
        project.agents.retain(|a| a.id != lead);
        project.queue.retain(|item| item.repo != repo);
        let folder = if gone {
            "Its new folder was deleted."
        } else {
            "Its folder was kept, because it is no longer as it was made."
        };
        let line = format!("Removed repo {name} and its team lead. {folder}");
        if let Some(agent) = project.agent_mut(chief) {
            if let Some(add_repo::RepoLine::Added(added)) = &mut agent.transcript[at].repo_line {
                added.undone = true;
            }
            // A briefing request that was not read yet is out of date.
            let old = format!("[from system] Added repo {name} at ");
            agent.inbox.retain(|mail| !mail.starts_with(&old));
        }
        agent_note(project, chief, &format!("The user pressed Undo. {line}"));
        if self.focus == Some(repo) {
            self.focus = None;
        }
        if self.selected == Some(lead) {
            self.selected = Some(chief);
        }
        if self.agent_popup.is_some_and(|(id, _)| id == lead) {
            self.agent_popup = None;
        }
        self.pulses.retain(|p| p.project != pi || p.lead != lead);
        self.issues.remove(&repo);
        self.lane_at.retain(|(r, _), _| *r != Some(repo));
        self.after_change(pi)
    }

    fn note_pulse(&mut self, pi: usize, from: AgentId, to: AgentId) {
        let Some(project) = self.state.projects.get(pi) else {
            return;
        };
        let role = |id| project.agent(id).map(|a| a.role.clone());
        let pulse = match (role(from), role(to)) {
            (Some(Role::Chief), Some(Role::Lead { .. })) => Some((to, true)),
            (Some(Role::Lead { .. }), Some(Role::Chief)) => Some((from, false)),
            _ => None,
        };
        if let Some((lead, down)) = pulse {
            self.pulses.push(Pulse {
                project: pi,
                lead,
                down,
                at: Instant::now(),
            });
        }
    }

    fn on_worktree(
        &mut self,
        pi: usize,
        card_id: u64,
        result: Result<(), String>,
    ) -> Task<Message> {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        let Some(worker) = project
            .cards
            .iter()
            .find(|c| c.id == card_id)
            .map(|c| c.worker)
        else {
            return Task::none();
        };
        // A late setup result must not overwrite the failure shown until Retry.
        if queue::broken_card(project, card_id) {
            return Task::none();
        }
        let mut broke = None;
        match result {
            Ok(()) => {
                if let Some(agent) = project.agent_mut(worker) {
                    agent.ready = true;
                }
            }
            Err(error) => {
                if let Some(agent) = project.agent_mut(worker) {
                    agent.push(
                        Who::System,
                        format!("Could not create the worktree: {error}"),
                    );
                    agent.error = format!("Could not make its folder: {error}");
                    // A worker that ran before (a reopened card) has a chat
                    // to keep, so only a first setup counts as an attempt.
                    broke = (!agent.primed).then(|| agent.error.clone());
                }
            }
        }
        if let Some(why) = broke {
            self.attempt_failed(pi, card_id, &why);
        }
        self.after_change(pi)
    }

    /// An attempt at a queued task failed: the task goes back to the queue,
    /// or after too many tries waits for the user.
    fn attempt_failed(&mut self, pi: usize, card_id: u64, why: &str) {
        let project = &mut self.state.projects[pi];
        let Some(card) = project.cards.iter().find(|c| c.id == card_id) else {
            return;
        };
        let (repo, issue) = (card.repo, card.issue.unwrap_or_default());
        let lead = project.lead_of(repo).map(|a| a.id);
        match queue::attempt_failed(project, card_id, why) {
            Some(queue::Failure::Retry { tries }) => {
                if let Some(lead) = lead {
                    let text = format!(
                        "Try {tries} of {} at issue #{issue} failed ({why}). The task is back in the queue.",
                        queue::MAX_FAILURES
                    );
                    agent_note(project, lead, &text);
                }
                self.remove_card(pi, card_id);
            }
            Some(queue::Failure::Broken) => queue::report_breaker(project, card_id),
            None => {}
        }
    }

    /// Lists the files the worker's turn `number` changed, off the window
    /// thread, for a line in its chat.
    fn turn_changes(&mut self, pi: usize, id: AgentId, number: u64) -> Task<Message> {
        let Some((started, start)) = self.turn_starts.remove(&(pi, id)) else {
            return Task::none();
        };
        let Some(agent) = self.state.projects.get(pi).and_then(|p| p.agent(id)) else {
            return Task::none();
        };
        if started != number {
            return Task::none();
        }
        let (folder, thread) = (agent.cwd.clone(), agent.turn_thread);
        Task::perform(changes::finish(folder, start), move |found| {
            Message::TurnChanged(pi, id, thread, found)
        })
    }

    fn poll_repo(&self, pi: usize, repo: usize) -> Task<Message> {
        let path = self
            .state
            .projects
            .get(pi)
            .and_then(|project| project.repos.get(repo))
            .map(|r| r.path.clone());
        // One `gh pr list` per repo at a time, and at most one every
        // `POLL_GAP` ticks: the answer for the same repo is the same anyway,
        // and a burst of turn ends must not become a burst of processes.
        if path.is_some() {
            let mut gate = self.poll_gate.lock().unwrap_or_else(|e| e.into_inner());
            let entry = gate.entry((pi, repo)).or_insert((0, false, false));
            let age = self.ticks.saturating_sub(entry.0);
            let running = entry.1 && age < POLL_LOST;
            if running || (entry.0 != 0 && age < POLL_GAP) {
                entry.2 = true;
                return Task::none();
            }
            *entry = (self.ticks.max(1), true, false);
        }
        match path {
            Some(path) => Task::perform(github::list_prs(path), move |result| {
                Message::Prs(pi, repo, result)
            }),
            None => Task::none(),
        }
    }

    /// Asks GitHub about every repo of the project that has cards.
    fn poll_project(&self, pi: usize) -> Task<Message> {
        let Some(project) = self.state.projects.get(pi) else {
            return Task::none();
        };
        let tasks = (0..project.repos.len())
            .filter(|repo| project.cards.iter().any(|c| c.repo == *repo))
            .map(|repo| self.poll_repo(pi, repo));
        Task::batch(tasks)
    }

    /// The `gh pr list` of this repo came back.
    fn poll_done(&self, pi: usize, repo: usize) {
        let mut gate = self.poll_gate.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = gate.get_mut(&(pi, repo)) {
            entry.1 = false;
        }
    }

    /// Runs the polls that were held back by the gate, once it allows.
    fn poll_wanted(&self) -> Task<Message> {
        let wanted: Vec<(usize, usize)> = {
            let gate = self.poll_gate.lock().unwrap_or_else(|e| e.into_inner());
            gate.iter().filter(|(_, e)| e.2).map(|(k, _)| *k).collect()
        };
        Task::batch(
            wanted
                .into_iter()
                .map(|(pi, repo)| self.poll_repo(pi, repo)),
        )
    }

    fn poll_all(&self) -> Task<Message> {
        Task::batch((0..self.state.projects.len()).map(|pi| self.poll_project(pi)))
    }

    /// New pull request facts arrived: update cards, drop merged ones, and
    /// ask workers to fix failing checks, requested changes and conflicts.
    fn on_prs(&mut self, pi: usize, repo: usize, prs: &[PrInfo]) -> Task<Message> {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        let mut merged = Vec::new();
        let mut alerts = Vec::new();
        let max_fix = project.max_fix;
        for card in project
            .cards
            .iter_mut()
            .filter(|c| c.repo == repo && !c.merged)
        {
            let newest = prs
                .iter()
                .filter(|pr| pr.branch == card.branch)
                .max_by_key(|pr| (pr.state == "OPEN", pr.number));
            let Some(pr) = newest else {
                continue;
            };
            if pr.state == "MERGED" {
                merged.push((card.id, pr.clone()));
                continue;
            }
            if let Some(agent) = project.agents.iter_mut().find(|a| a.id == card.worker) {
                agent.kept.clear();
            }
            card.pr = Some(pr.clone());
            let (_, label, fixable) = pr.placement();
            if !fixable || card.marks.ended.is_some() {
                card.last_alert.clear();
            } else if card.last_alert != label && card.fix_attempts < max_fix {
                card.last_alert = label.clone();
                card.fix_attempts += 1;
                alerts.push((card.worker, pr.number, label));
            }
        }
        for (worker, number, label) in alerts {
            let text = format!(
                "Pull request #{number}: {label}. Look at it with `gh pr checks {number}` and `gh pr view {number} --comments`, fix it on your branch, and push."
            );
            project.deliver(worker, "system", &text);
        }
        // Before the events, so a task that is tried again is not reported.
        let now = model::now();
        let mut silent = queue::silent_exits(project, repo, now);
        silent.retain(|card| !merged.iter().any(|(id, _)| id == card));
        for card_id in silent {
            self.attempt_failed(pi, card_id, "the worker ended without a word");
        }
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        events::after_poll(project, repo, prs, now);
        // A merged card's folder is looked at before anything is removed.
        let mut tasks = Vec::new();
        for (card_id, pr) in merged {
            let Some(project) = self.state.projects.get(pi) else {
                break;
            };
            let Some(card) = project.cards.iter().find(|c| c.id == card_id) else {
                continue;
            };
            // A folder that was kept is looked at again only when something
            // happened: its worker's turn ended (the card ended, new work), or
            // the slow sweep is due. The first look is at the start.
            if let (Some(agent), Some(last)) = (
                project.agent(card.worker),
                self.kept_looks.get(&(pi, card_id)),
            ) {
                // The other pull request that held the folder is over.
                let other_over = last
                    .other_pr
                    .is_some_and(|n| prs.iter().any(|pr| pr.number == n && pr.state != "OPEN"));
                if !agent.kept.is_empty()
                    && agent.turn_ended < last.time
                    && !other_over
                    && self.ticks.saturating_sub(last.tick) < KEPT_SWEEP
                {
                    continue;
                }
            }
            self.kept_looks.insert(
                (pi, card_id),
                KeptLook {
                    tick: self.ticks,
                    time: model::now(),
                    other_pr: None,
                },
            );
            let (folder, branch) = (card.worktree.clone(), card.branch.clone());
            let others = other_branches(project, card);
            let prs = prs.to_vec();
            let started = model::now();
            let look = move || {
                let (work, other_pr) = keep::look(&folder, &branch, &others, &prs);
                Merged {
                    pr,
                    work,
                    other_pr,
                    started,
                }
            };
            tasks.push(Task::future(tokio::task::spawn_blocking(look)).then(
                move |found| match found {
                    Ok(found) => Task::done(Message::MergedChecked(pi, card_id, Box::new(found))),
                    Err(_) => Task::none(),
                },
            ));
        }
        self.notice = None;
        tasks.push(self.review_poll(pi, repo));
        tasks.push(self.after_change(pi));
        Task::batch(tasks)
    }

    /// Ships a merged card, or keeps its worker and says why. A kept card is
    /// looked at again with every answer from GitHub.
    fn on_merged(&mut self, pi: usize, card_id: u64, found: Merged) -> Task<Message> {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        let Some(card) = project.cards.iter().find(|c| c.id == card_id && !c.merged) else {
            return Task::none();
        };
        let (worker, repo, issue) = (card.worker, card.repo, card.issue);
        let (title, worktree) = (card.title.clone(), card.worktree.clone());
        let branch = card.branch.clone();
        let number = found.pr.number;
        let lead = project.lead_of(repo).map(|a| a.name.clone());
        let now = model::now();
        let mut facts = keep::Facts {
            work: found.work,
            other_pr: found.other_pr,
            ..Default::default()
        };
        if let Some(agent) = project.agent(worker) {
            // A turn ended while git looked: the answer is already old.
            if agent.turn_ended > found.started {
                return Task::none();
            }
            let sent = agent
                .transcript
                .iter()
                .rev()
                .find(|e| matches!(&e.who, Who::From(name) if Some(name) == lead.as_ref()))
                .map_or(0, |e| e.at);
            // A failed turn leaves its mail in the notes.
            facts.unread_mail = !agent.inbox.is_empty()
                || agent
                    .notes
                    .iter()
                    .any(|n| n.starts_with("[from ") && !n.starts_with("[from system]"));
            facts.fresh_task = keep::fresh_task(sent, agent.turn_ended, now);
            facts.busy = agent.busy;
        }
        if let Some(last) = self.kept_looks.get_mut(&(pi, card_id)) {
            last.other_pr = found.other_pr;
        }
        let why = keep::reason(found.pr.number, facts);
        if let Some(card) = project.cards.iter_mut().find(|c| c.id == card_id) {
            card.pr = Some(found.pr);
        }
        let mut tasks = Vec::new();
        match why {
            Some(why) => {
                if let Some(issue) = issue {
                    queue::merged(project, repo, issue, &title);
                }
                if let Some(agent) = project.agent_mut(worker) {
                    agent.kept = why;
                }
            }
            None => {
                let tidy = project.repos.get(repo).map(|repo| Tidy {
                    repo: repo.path.clone(),
                    worktree,
                    branch,
                    title,
                    why: TidyWhy::Merged,
                    pr: Some(number),
                    seed_running: false,
                    seed_off: repo.seed_off,
                    seed_list: repo.seed_folders.clone(),
                });
                self.ship_card(pi, card_id);
                if let Some(tidy) = tidy {
                    tasks.push(self.start_tidy(pi, worker, card_id, tidy));
                }
            }
        }
        tasks.push(self.after_change(pi));
        Task::batch(tasks)
    }

    /// Waits until the worker's and the reviewer's processes are gone, then
    /// asks for the folder to be checked and removed (`Message::TidyReady`).
    /// The check itself is made at removal time, on a thread, by
    /// `keep::remove_if_clean`.
    fn start_tidy(&self, pi: usize, worker: AgentId, card_id: u64, tidy: Tidy) -> Task<Message> {
        let mut earlier = self.ending_of(pi, worker);
        earlier.extend(self.reviews.ending_of(pi, card_id));
        let tidy = Box::new(tidy);
        Task::future(async move {
            runner::tree::ended(earlier).await;
            // A copy still running for this folder ends first.
            let mut tidy = tidy;
            tidy.seed_running = !seed::cancel_and_wait(&tidy.worktree).await;
            Message::TidyReady(pi, card_id, tidy)
        })
    }

    fn merge(&mut self, card_id: u64) -> Task<Message> {
        let Some(pi) = self.state.current else {
            return Task::none();
        };
        let project = &self.state.projects[pi];
        let target = project
            .cards
            .iter()
            .find(|c| c.id == card_id)
            .and_then(|card| {
                let number = card.pr.as_ref()?.number;
                let path = project.repos.get(card.repo)?.path.clone();
                Some((path, number))
            });
        match target {
            Some((path, number)) => {
                self.notice = Some(format!("Merging #{number}…"));
                Task::perform(github::merge(path, number, None), move |result| {
                    Message::Merged(pi, result)
                })
            }
            None => Task::none(),
        }
    }

    /// A card's pull request was merged: its worker is done, and the card
    /// moves to the Shipped column. Only the newest few per repo stay visible.
    fn ship_card(&mut self, pi: usize, card_id: u64) {
        const KEPT: usize = 8;
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        let Some(card) = project.cards.iter_mut().find(|c| c.id == card_id) else {
            return;
        };
        card.merged = true;
        card.needs_user = false;
        card.updated = model::now();
        card.merged_at = card.updated;
        let (worker, repo, closed) = (card.worker, card.repo, card.closed);
        // Its turn ends below, so closing the app cuts nothing.
        if let Some(agent) = project.agents.iter_mut().find(|a| a.id == worker) {
            agent.in_flight = false;
        }
        // A closed card keeps its worker and chat, and stays closed.
        if closed && let Some(pr) = &mut card.pr {
            pr.state = "MERGED".to_owned();
        }
        if let Some(issue) = card.issue {
            let title = card.title.clone();
            queue::merged(project, repo, issue, &title);
        }
        if !closed {
            project.agents.retain(|a| a.id != worker);
        }
        let mut shipped: Vec<(u64, u64)> = project
            .cards
            .iter()
            // Closed cards keep their chat, so they are never trimmed.
            // Nor are the ones a lead ended.
            .filter(|c| c.merged && !c.closed && c.marks.ended.is_none() && c.repo == repo)
            .map(|c| (c.updated, c.id))
            .collect();
        shipped.sort();
        let old: std::collections::HashSet<_> =
            shipped.iter().rev().skip(KEPT).map(|c| c.1).collect();
        if !old.is_empty() {
            // Trimming the board must not send archived talk back to General.
            // Keep its card off the board while the transcript still needs it.
            let homes = project.homes();
            let talk: std::collections::HashSet<_> = project
                .chief()
                .into_iter()
                .flat_map(|a| &a.transcript)
                .filter_map(|e| match homes.of(e.thread) {
                    model::Thread::Card(id) => Some(id),
                    model::Thread::General => None,
                })
                .collect();
            project.cards.retain_mut(|card| {
                if !old.contains(&card.id) {
                    return true;
                }
                card.marks.archived = true;
                talk.contains(&card.id)
            });
        }
        // The worker's folder is removed by the caller, after `ending_of`
        // says its tree is gone; nothing else here touches a folder.
        self.halt(pi, worker, Halt::App);
        if !closed && self.selected == Some(worker) && self.state.current == Some(pi) {
            self.selected = self.state.projects[pi].chief().map(|a| a.id);
        }
    }

    /// The user's Remove card.
    fn dismiss(&mut self, pi: usize, card_id: u64) -> Task<Message> {
        if self.state.current == Some(pi) && self.popup.is_some_and(|(open, _)| open == card_id) {
            self.popup = None;
            self.remove_ask = None;
            self.cancel_ask = None;
        }
        let Some(project) = self.state.projects.get_mut(pi) else {
            return Task::none();
        };
        queue::reopen(project, card_id);
        self.remove_card(pi, card_id);
        self.after_change(pi)
    }

    /// Takes a card and its worker off the board.
    fn remove_card(&mut self, pi: usize, card_id: u64) {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        let Some(position) = project.cards.iter().position(|c| c.id == card_id) else {
            return;
        };
        let card: Card = project.cards.remove(position);
        self.reviews.abort(pi, card.id);
        project.agents.retain(|a| a.id != card.worker);
        // No folder is removed here: the branch and its worktree are left as
        // they are, and agent ids are never used again, so nothing starts in
        // them. The stopped tree is listed in `ending` until it is gone.
        self.halt(pi, card.worker, Halt::App);
        if self.selected == Some(card.worker) && self.state.current == Some(pi) {
            self.selected = self.state.projects[pi].chief().map(|a| a.id);
        }
    }
}

/// Closes the window once the stopped agents are gone: on macOS and Linux
/// they would otherwise be left running.
fn exit_when_ended() -> Task<Message> {
    Task::future(runner::tree::all_ended())
        .discard()
        .chain(iced::exit())
}

/// Why a worker's folder is to be removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TidyWhy {
    /// A lead ended the card as cancelled.
    Cancelled,
    /// The user's Cancel button; the card is gone.
    UserCancel,
    /// Its pull request merged.
    Merged,
}

/// A folder to remove after its worker stopped, if it is still wanted then.
#[derive(Debug, Clone)]
pub struct Tidy {
    repo: PathBuf,
    worktree: PathBuf,
    branch: String,
    title: String,
    why: TidyWhy,
    /// The pull request that merged.
    pr: Option<u64>,
    /// A seed copy into the folder had not stopped when the wait ended.
    seed_running: bool,
    /// The repo's seed settings (see `seed::folders_from`); the list itself is
    /// made on the thread that cleans, as it looks at the disk.
    seed_off: bool,
    seed_list: Vec<String>,
}

/// Checks and removes the folder of `tidy`; `Some(reason)` when it was kept.
/// Runs git: not on the UI thread.
fn tidy_now(tidy: &Tidy) -> Option<String> {
    if tidy.seed_running {
        return Some("kept: seed copy still running".to_owned());
    }
    let kept = keep::remove_if_clean(&tidy.repo, &tidy.worktree, &tidy.branch, tidy.pr).err()?;
    // The folder stays, but its ignored build output goes.
    match build_clean::clean(
        &tidy.repo,
        &tidy.worktree,
        &seed::folders_from(&tidy.repo, tidy.seed_off, &tidy.seed_list),
    ) {
        Ok(_) => Some(kept),
        Err(why) => Some(format!("{kept}; build output kept: {why}")),
    }
}

impl Tidy {
    /// After the wait: is the card still in the state that asked for this? A
    /// card that was reopened, or a folder another card uses now, is left.
    fn wanted(&self, project: &Project, card_id: u64) -> bool {
        let card = project.cards.iter().find(|c| c.id == card_id);
        let shared = project.cards.iter().any(|c| {
            c.id != card_id && c.worktree == self.worktree && !c.merged && c.marks.ended.is_none()
        });
        let state = match self.why {
            TidyWhy::Cancelled => card.is_some_and(|c| {
                c.marks
                    .ended
                    .as_ref()
                    .is_some_and(|e| e.outcome == card_tools::Outcome::Cancelled)
                    && project.agent(c.worker).is_none_or(|a| !a.busy)
            }),
            TidyWhy::UserCancel => card.is_none(),
            TidyWhy::Merged => card.is_none_or(|c| c.merged && c.marks.ended.is_none()),
        };
        state && !shared
    }
}

/// What was found about a card whose pull request merged.
#[derive(Debug, Clone)]
pub struct Merged {
    pr: PrInfo,
    work: keep::Work,
    other_pr: Option<u64>,
    /// When the look started, in seconds.
    started: u64,
}

/// The branches that belong to the repo's other cards.
fn other_branches(project: &Project, card: &Card) -> Vec<String> {
    project
        .cards
        .iter()
        .filter(|c| c.repo == card.repo && c.id != card.id)
        .map(|c| c.branch.clone())
        .collect()
}

/// The answer to a message for a worker that is no longer there.
fn gone_note(project: &Project, to: &str) -> Option<String> {
    let name = to.trim().to_lowercase();
    let id: u64 = name.strip_prefix("worker:")?.parse().ok()?;
    // Card ids are never given out twice.
    if id == 0 || id > project.next_id {
        return None;
    }
    let merged = project
        .cards
        .iter()
        .find(|c| c.id == id && c.merged)
        .and_then(|c| c.pr.as_ref());
    Some(match merged {
        Some(pr) => format!(
            "{name} finished when PR #{} merged; start a new worker to continue.",
            pr.number
        ),
        None => format!("{name} has finished or was removed; start a new worker to continue."),
    })
}

/// Build the project or return the setup step and problem to show.
fn build_project(form: &Form) -> Result<Project, (usize, String)> {
    let name = form.name.trim().to_owned();
    if name.is_empty() {
        return Err((1, words::NAME_REQUIRED.to_owned()));
    }
    let mut repos: Vec<Repo> = Vec::new();
    for raw in form
        .repos
        .iter()
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
    {
        let path = PathBuf::from(raw);
        if !path.join(".git").exists() {
            return Err((1, words::NOT_GIT.to_owned()));
        }
        let repo_name = rename::default_name(&path, repos.iter().map(|r| r.name.as_str()));
        let mut repo = Repo {
            mcp_approved: None,
            claude_approved: Default::default(),
            name: repo_name,
            path,
            seed_folders: Vec::new(),
            seed_off: false,
            seed_from_workers: false,
            managed_seed: false,
            max_workers: 0,
            github: None,
        };
        pin_repo(&mut repo);
        repos.push(repo);
    }
    if repos.is_empty() {
        return Err((1, words::NEED_FOLDER.to_owned()));
    }
    let chief_spec = ModelSpec::parse(&form.chief)
        .ok_or_else(|| (2, "Pick a model for the orchestrator.".to_owned()))?;
    let worker_specs: Vec<ModelSpec> = form
        .workers
        .split(',')
        .filter_map(ModelSpec::parse)
        .collect();
    if worker_specs.is_empty() {
        return Err((2, "Pick at least one worker model.".to_owned()));
    }

    let mut project = Project {
        key: model::fresh_key(),
        name,
        repos,
        agents: Vec::new(),
        cards: Vec::new(),
        chief_spec: chief_spec.clone(),
        worker_specs,
        reviewer_spec: None,
        sugento_tools_only: false,
        live_session: true,
        full_access: form.full_access,
        next_id: 0,
        last_mail: 0,
        max_running: 5,
        max_fix: 3,
        chief_check_minutes: crate::heartbeat::default_chief_minutes(),
        report_minutes: crate::digest::DEFAULT_REPORT_MINUTES,
        lead_check_minutes: crate::heartbeat::default_lead_minutes(),
        quiet_minutes: crate::resume::default_quiet_minutes(),
        // The orchestrator sets them up from the first prompt.
        columns: Vec::new(),
        bad_column_sets: 0,
        profile: Default::default(),
        last_column_id: 0,
        user_order: false,
        suggested: Vec::new(),
        column_time: Default::default(),
        mode: Default::default(),
        queue: Vec::new(),
        talk_in_general: Some(Default::default()),
        open_threads: Default::default(),
        decisions: Vec::new(),
        decided: 0,
        goal: String::new(),
        brief_edits: 0,
    };
    let chief_id = project.next();
    let home = project.repos[0].path.clone();
    project.agents.push(Agent::new(
        chief_id,
        "chief".to_owned(),
        Role::Chief,
        chief_spec.clone(),
        home,
    ));
    for index in 0..project.repos.len() {
        let id = project.next();
        let repo = project.repos[index].clone();
        project.agents.push(Agent::new(
            id,
            format!("lead:{}", rename::slug(&repo.name)),
            Role::Lead { repo: index },
            chief_spec.clone(),
            repo.path,
        ));
    }
    Ok(project)
}

/// Puts a repo in the project, with its own team lead. Gives back the lead's
/// id and address.
fn attach_repo(
    project: &mut Project,
    name: String,
    path: PathBuf,
    github: Option<String>,
) -> (AgentId, String) {
    let index = project.repos.len();
    let id = project.next();
    let lead = format!("lead:{}", rename::slug(&name));
    project.agents.push(Agent::new(
        id,
        lead.clone(),
        Role::Lead { repo: index },
        project.chief_spec.clone(),
        path.clone(),
    ));
    let mut repo = Repo {
        mcp_approved: None,
        claude_approved: Default::default(),
        name,
        path,
        seed_folders: Vec::new(),
        seed_off: false,
        seed_from_workers: false,
        managed_seed: false,
        max_workers: 0,
        github,
    };
    // The repo is recorded and pinned now, also when it has no GitHub repo
    // (one that was just made, or a local one): its `gh` calls are refused,
    // so an origin an agent adds later is not acted on in this session. Only
    // the app's own `gh repo create` is let through (`safe_git::gh_for_create`);
    // after a good publish `record_github` pins `owner/name`.
    // No git runs here (this is the UI thread): a repo with no record yet is
    // looked at in the background (`look_origins`) and is refused until then.
    pin_repo(&mut repo);
    project.repos.push(repo);
    (id, lead)
}

/// Tells `gh` about every repo that already has a record, and gives back the
/// folders that have none yet (their first look is `look_origins`, which runs
/// off the UI thread). The record is `None` until the app has looked once; the
/// look reads the repo's `origin` and saves either the `owner/name` or an
/// explicit empty value for "looked, no GitHub repo". From then on the record
/// is used and the remote is never asked, so a later hostile remote URL (also
/// one an agent adds to a local-only repo) changes nothing. A repo with no
/// record, or recorded as having none, has its `gh` calls refused.
fn pin_repos(state: &mut State) -> Vec<PathBuf> {
    let mut unrecorded = Vec::new();
    for project in &mut state.projects {
        for repo in &mut project.repos {
            if repo.github.is_none() {
                // Refused until the first look is back.
                safe_git::pin(&repo.path, None);
                unrecorded.push(repo.path.clone());
            } else {
                safe_git::pin(
                    &repo.path,
                    repo.github.clone().filter(|slug| !slug.is_empty()),
                );
            }
        }
    }
    unrecorded
}

/// Looks at the `origin` of each folder on a background thread.
fn origin_task(paths: Vec<PathBuf>) -> Task<Message> {
    if paths.is_empty() {
        return Task::none();
    }
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || look_origins(paths))
                .await
                .unwrap_or_default()
        },
        Message::OriginsLooked,
    )
}

/// The first look at the `origin` of each folder (`git` runs here, so this is
/// for a background thread). An empty text is "looked, no GitHub repo".
fn look_origins(paths: Vec<PathBuf>) -> Vec<(PathBuf, String)> {
    paths
        .into_iter()
        .map(|path| {
            let slug = safe_git::origin_slug(&path).unwrap_or_default();
            (path, slug)
        })
        .collect()
}

fn pin_repo(repo: &mut Repo) {
    // Never runs git: a repo with no record is pinned as having none (its
    // `gh` calls are refused) until its first look is back.
    safe_git::pin(
        &repo.path,
        repo.github.clone().filter(|slug| !slug.is_empty()),
    );
}

impl App {
    /// Records what the first look found. A repo that got a record in the
    /// meantime keeps it. `true` when a record was made (the caller saves).
    fn origins_known(&mut self, found: Vec<(PathBuf, String)>) -> bool {
        let mut made = false;
        for project in &mut self.state.projects {
            for repo in &mut project.repos {
                let Some((_, slug)) = found.iter().find(|(path, _)| *path == repo.path) else {
                    continue;
                };
                if repo.github.is_none() {
                    repo.github = Some(slug.clone());
                    made = true;
                    pin_repo(repo);
                }
            }
        }
        made
    }

    /// Records the GitHub repo the app just made for a lead's repo.
    fn record_github(&mut self, pi: usize, lead: &str, slug: &str) {
        let Some(project) = self.state.projects.get_mut(pi) else {
            return;
        };
        let index = project.agents.iter().find_map(|agent| match agent.role {
            Role::Lead { repo } if agent.name == lead => Some(repo),
            _ => None,
        });
        if let Some(repo) = index.and_then(|i| project.repos.get_mut(i)) {
            repo.github = Some(slug.to_owned());
            safe_git::pin(&repo.path, repo.github.clone());
        }
    }
}

/// At start: settles folders an earlier run was making when it closed, on a
/// background thread (it reads files). The finished ones come back as
/// `Message::HalfMade`. Nothing is deleted.
fn recover_task(state: &model::State) -> Task<Message> {
    let Some(dir) = store::folder() else {
        return Task::none();
    };
    let parents: Vec<(u64, PathBuf)> = state
        .projects
        .iter()
        .filter_map(|p| Some((p.key, p.repos.first()?.path.parent()?.to_path_buf())))
        .collect();
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || add_repo::recover(&dir, &parents))
                .await
                .unwrap_or_default()
        },
        Message::HalfMade,
    )
}

/// A finished folder found at start becomes a repo of its project (a local
/// one, no GitHub). Gives back the projects that changed.
fn adopt_recovered(state: &mut model::State, found: Vec<add_repo::Pending>) -> Vec<usize> {
    let mut changed = Vec::new();
    for pending in found {
        let Some(pi) = state.projects.iter().position(|p| p.key == pending.project) else {
            continue;
        };
        let project = &mut state.projects[pi];
        if project.repos.iter().any(|r| r.path == pending.path) {
            continue;
        }
        attach_repo(project, pending.repo, pending.path, Some(String::new()));
        changed.push(pi);
    }
    changed
}

/// The folder an `add_repo` request would create, if it is allowed.
fn plan_repo(project: &Project, request: &add_repo::Request) -> Result<PathBuf, String> {
    // Tests make their folders in the temp folder, which is not under the
    // home folder everywhere.
    let home = if cfg!(test) {
        Some(std::env::temp_dir())
    } else {
        dirs::home_dir()
    };
    add_repo::plan(project, request, &home.ok_or("There is no home folder.")?)
}

fn repo_refused(why: &str) -> String {
    format!("`add_repo` was refused, nothing was created: {why}")
}

/// Says why a repo's folder cannot be changed right now, if a worker of
/// that repo is busy or its worktree is still being made.
fn workers_busy(project: &Project, repo: usize) -> Option<String> {
    let busy = project.agents.iter().any(|agent| {
        let Role::Worker { repo: r, card } = agent.role else {
            return false;
        };
        // A worker whose worktree failed stays not ready, but is not busy.
        let setting_up = !agent.ready
            && agent.error.is_empty()
            && project.cards.iter().any(|c| c.id == card && !c.merged);
        r == repo && (agent.busy || setting_up)
    });
    busy.then(|| {
        "A worker of this repo is busy. Wait for it to finish, or stop it, then change the folder."
            .to_owned()
    })
}

/// The GitHub `owner/name` of the repo in a folder.
fn github_repo(folder: &Path) -> Result<String, String> {
    let shown = folder.display();
    match setup::inspect(&folder.display().to_string()) {
        setup::RepoCheck::Good(name) => Ok(name),
        setup::RepoCheck::Empty | setup::RepoCheck::Missing => {
            Err(format!("The folder {shown} does not exist."))
        }
        setup::RepoCheck::NotGit => Err(format!("{shown} is not a git repo (no .git inside).")),
        setup::RepoCheck::NoGithub => Err(format!("{shown} has no GitHub address.")),
    }
}

/// Moves one repo of a project to another folder of the same GitHub repo,
/// with every saved path that pointed into the old one. Nothing changes
/// when it returns an error.
fn change_repo_folder(project: &mut Project, repo: usize, new: PathBuf) -> Result<(), String> {
    if let Some(problem) = workers_busy(project, repo) {
        return Err(problem);
    }
    let Some(info) = project.repos.get(repo) else {
        return Ok(());
    };
    let (name, old) = (info.name.clone(), info.path.clone());
    if old == new {
        return Ok(());
    }
    if project.repos.iter().any(|r| r.path == new) {
        return Err("That folder is already a repo of this project.".to_owned());
    }
    let found = github_repo(&new)?;
    let wanted = github_repo(&old)
        .map_err(|why| format!("Cannot check the new folder against the current one. {why}"))?;
    if !found.eq_ignore_ascii_case(&wanted) {
        return Err(format!(
            "That folder is the GitHub repo {found}, but this repo is {wanted}."
        ));
    }
    let moved = |path: &mut PathBuf| *path = moved_path(&old, &new, path);
    project.repos.iter_mut().for_each(|r| moved(&mut r.path));
    project.agents.iter_mut().for_each(|a| moved(&mut a.cwd));
    project
        .cards
        .iter_mut()
        .for_each(|c| moved(&mut c.worktree));
    // The chief and the lead were told the old folder; tell them the new one.
    let note = format!(
        "The folder of repo `{name}` changed from {} to {}.",
        old.display(),
        new.display()
    );
    let told: Vec<AgentId> = [project.chief(), project.lead_of(repo)]
        .into_iter()
        .flatten()
        .map(|a| a.id)
        .collect();
    for id in told {
        agent_note(project, id, &note);
    }
    Ok(())
}

/// Where `path` is after the folder `old` became `new`. A path that is not
/// `old` or inside it stays as it is. Windows ignores upper and lower case.
fn moved_path(old: &Path, new: &Path, path: &Path) -> PathBuf {
    let same = |a: std::path::Component, b: std::path::Component| {
        if cfg!(windows) {
            a.as_os_str().to_string_lossy().to_lowercase()
                == b.as_os_str().to_string_lossy().to_lowercase()
        } else {
            a == b
        }
    };
    if old.as_os_str().is_empty() {
        return path.to_path_buf();
    }
    let mut parts = path.components();
    for wanted in old.components() {
        match parts.next() {
            Some(part) if same(part, wanted) => {}
            _ => return path.to_path_buf(),
        }
    }
    let rest = parts.as_path();
    if rest.as_os_str().is_empty() {
        new.to_path_buf()
    } else {
        new.join(rest)
    }
}

/// An action that was carried out, with the work it started and, when the
/// sender should know how it went, one line about it.
struct Applied(Option<Task<Message>>, Option<&'static str>);

/// An action that was not carried out. The agent is told why.
#[derive(Debug)]
struct Refused {
    why: String,
    /// Start a turn to say so, instead of waiting for the next one.
    wake: bool,
}

impl From<String> for Refused {
    fn from(why: String) -> Self {
        Self { why, wake: false }
    }
}

impl From<&str> for Refused {
    fn from(why: &str) -> Self {
        why.to_owned().into()
    }
}

/// One running turn of an agent.
struct Turn {
    number: u64,
    handle: iced::task::Handle,
    /// The tool's process and everything it starts.
    tree: Tree,
    /// The turn's right to call the MCP server; dropped with the turn.
    pass: Option<mcp::Pass>,
    /// The turn has Sugento's tools (its own pass, or a live process's).
    tools: bool,
    /// The live process closes when this turn ends (its tools did not connect).
    retire_live: bool,
    /// This turn was started in an archive or its card closed mid-turn.
    /// Discard even a late session id and retire the process on completion.
    discard_chat: bool,
    /// This turn ran in a live session.
    live: bool,
    /// The tool said Sugento's server is connected.
    connected: bool,
    /// What this turn did through tools.
    used: Vec<Action>,
    /// The answers given, by request, so a repeated request acts once.
    answers: HashMap<String, Result<String, String>>,
    /// The version of the instructions in its prompt, if it has them.
    instructions: Option<String>,
    /// Monotonic start time, kept after first output for long lead steps.
    sent: Instant,
    answered: bool,
    /// The turn continued a saved chat (`--resume`).
    resumed: bool,
    /// The tool gave text or a tool call.
    output: bool,
    /// The tool's result said `num_turns: 0` with no text.
    empty: bool,
    /// Set when the turn runs in a card thread's own chat: the card, and what
    /// the chat knows of it after this turn (kept once the tool has the prompt).
    chat: Option<(u64, thread_brief::Told)>,
    /// Set when the orchestrator's turn runs in General: how many decisions
    /// it has heard after this turn (kept once the tool has the prompt).
    general: Option<thread_brief::General>,
    /// All the turn was told, for tests that count the text sent.
    #[cfg(test)]
    prompt: String,
    /// The agent may switch tools while this turn is still running.
    requested_spec: ModelSpec,
    /// How many killed processes of this agent the turn waits for first.
    #[cfg(test)]
    waits_for: usize,
}

/// Why an agent's process is stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Halt {
    /// Stop or Cancel: nothing but a message from the user starts it again.
    User,
    /// The app's own reason (a new message, a removed card, closing).
    App,
}

/// Ends the agent processes a crashed run left behind, and from now on notes
/// the ones this run starts. Only those working in a project's worktrees.
fn end_leftovers(projects: &[Project]) {
    let Some(folder) = store::folder() else {
        return;
    };
    let worktrees: Vec<PathBuf> = projects
        .iter()
        .flat_map(|project| &project.repos)
        .filter_map(|repo| Some(repo.path.parent()?.join(".sugento-worktrees")))
        .collect();
    runner::leftovers::start(folder.join("running"), &worktrees);
}

const QUESTION_CUT: &str = "Paused to read a worker's question.";
const LONG_STEP_CUT: &str = "Paused after 10 minutes to read messages. Work will resume afterward.";
const CARRY_ON: &str = "Your last step ran for at least 10 minutes. Read the messages below, reply where needed, then continue where you left off.";

/// May this agent start a turn? Only workers count toward the limit and wait;
/// the orchestrator and the leads never do. `team` is every agent's role and
/// whether it is busy.
fn may_start<'a>(
    role: &Role,
    team: impl Iterator<Item = (&'a Role, bool)>,
    max_running: usize,
) -> bool {
    let worker = |role: &Role| matches!(role, Role::Worker { .. });
    !worker(role) || team.filter(|(r, busy)| *busy && worker(r)).count() < max_running
}

/// Joins everything a turn is told. `interrupted`: the user stopped the
/// turn before this one to say something.
const UPDATED: &str = "Your instructions were updated. They replace the earlier ones:";

/// The instructions a turn starting now must carry, and their version: all of
/// them on the first turn, and once more after they changed.
fn instructions_for(project: &Project, agent: &Agent, tools: bool) -> (String, Option<String>) {
    instructions_in(project, agent, tools, (agent.primed, &agent.instructions))
}

/// `instructions_for`, for a chat that has `given`: whether it has any
/// instructions, and of which version. A card thread has a chat of its own.
fn instructions_in(
    project: &Project,
    agent: &Agent,
    tools: bool,
    given: (bool, &str),
) -> (String, Option<String>) {
    let mut version = prompts::version(project, agent);
    if tools {
        version.push_str("+tools");
    }
    let (primed, held) = given;
    if primed && held == version {
        return (String::new(), None);
    }
    let mut text = prompts::instructions(project, agent, tools);
    if primed {
        text = format!("{UPDATED}\n{text}");
    }
    (text, Some(version))
}

/// The instructions of a turn that should have Sugento's tools (`wanted`) and
/// has them or not. Without them the agent is told so: an earlier turn of its
/// session may have said otherwise.
#[cfg(test)]
fn opening(
    project: &Project,
    agent: &Agent,
    wanted: bool,
    given: bool,
) -> (String, Option<String>) {
    opening_in(project, agent, wanted, given, None)
}

/// The orchestrator chat of a card thread, when the next turn is in one: its
/// card. Only the orchestrator has them, including one-off archived turns.
fn thread_card(project: &Project, agent: &Agent) -> Option<u64> {
    match project.home(agent.reply_thread) {
        model::Thread::Card(card) if agent.role == Role::Chief => Some(card),
        _ => None,
    }
}

/// `opening` for the chat of card thread `chat`, if the turn is in one.
fn opening_in(
    project: &Project,
    agent: &Agent,
    wanted: bool,
    given: bool,
    chat: Option<u64>,
) -> (String, Option<String>) {
    let held = chat.map(|card| agent.chats.get(&card).cloned().unwrap_or_default());
    let (mut text, version) = match &held {
        Some(held) => instructions_in(
            project,
            agent,
            given,
            (held.session.is_some(), &held.instructions),
        ),
        None => instructions_for(project, agent, given),
    };
    if wanted && !given {
        text.push_str(NO_TOOLS);
    }
    (text, version)
}

/// Looks at a repo for Git LFS off the window thread; `LfsKnown` follows.
fn lfs_look(repo: std::path::PathBuf) -> Task<Message> {
    Task::perform(
        async move {
            let _ = tokio::task::spawn_blocking(move || prompts::lfs_scan(&repo)).await;
        },
        |()| Message::LfsKnown,
    )
}

/// Removes the "Checking the repo for Git LFS..." card line from every worker
/// that does not wait for the check any more (stopped, cancelled, card over,
/// started, or the limit has passed).
fn clear_lfs_lines(project: &mut Project) {
    let waiting: Vec<u64> = project
        .agents
        .iter()
        .filter(|a| {
            !a.busy
                && a.ready
                && !a.inbox.is_empty()
                && resume::may_start(a)
                && !project.archived(a)
                && !project.rests(a)
                && prompts::lfs_repo(project, a).is_some_and(|repo| !prompts::lfs_ready(&repo))
        })
        .filter_map(|a| match a.role {
            Role::Worker { card, .. } => Some(card),
            _ => None,
        })
        .collect();
    for card in &mut project.cards {
        if card.design.status_line == prompts::LFS_WAIT_LINE
            && (card.is_over() || !waiting.contains(&card.id))
        {
            card.design.status_line.clear();
        }
    }
}

/// After the limit, wakes the pump so waiting workers start without the LFS
/// line (the look goes on in the background). Logs one line.
fn lfs_limit_wake(repo: std::path::PathBuf) -> Task<Message> {
    let limit = prompts::lfs_limit(&repo);
    Task::perform(
        async move {
            let _ = tokio::task::spawn_blocking(move || {
                std::thread::sleep(limit);
                if prompts::lfs_answer(&repo).is_none() {
                    eprintln!(
                        "Git LFS check of {} took over {} s; workers start without the LFS line.",
                        repo.display(),
                        limit.as_secs()
                    );
                }
            })
            .await;
        },
        |()| Message::LfsKnown,
    )
}

const NO_TOOLS: &str = "You have no Sugento tools in this turn: use the `sugento` block.\n\n";

fn turn_prompt(preamble: String, interrupted: bool, notes: &[String], mail: &[String]) -> String {
    let mut prompt = preamble;
    if interrupted {
        prompt.push_str("The user interrupted your earlier turn with a new message.\n\n");
    }
    for note in notes {
        prompt.push_str(note);
        prompt.push_str("\n\n");
    }
    prompt.push_str(&mail.join("\n\n"));
    prompt
}

/// With tools connected, what a tool does is not carried out from the block.
fn by_block(connected: bool, action: &Action) -> bool {
    let by_tool = matches!(
        action,
        Action::Tell { .. } | Action::Done { .. } | Action::AskUser { .. }
    );
    !(connected && by_tool)
}

/// Did a tool already do this action of the block? A message has to match in
/// target and text; a task ends once, in whatever words, and so does what is
/// done to one card.
fn did(used: &Action, wanted: &Action) -> bool {
    match (used, wanted) {
        (Action::Done { .. } | Action::Report { .. }, Action::Done { .. }) => true,
        (
            Action::Tell { to, text, .. },
            Action::Tell {
                to: other,
                text: said,
                ..
            },
        ) => to.trim() == other.trim() && text.trim() == said.trim(),
        (Action::AskUser { text, .. }, Action::AskUser { text: said, .. }) => {
            text.trim() == said.trim()
        }
        (Action::FinishCard { card, .. }, Action::FinishCard { card: other, .. })
        | (Action::ReopenCard { card, .. }, Action::ReopenCard { card: other, .. })
        | (Action::MoveCard { card, .. }, Action::MoveCard { card: other, .. }) => card == other,
        _ => used == wanted,
    }
}

/// One plain line for the actions of the block that were not carried out
/// because a tool call of the turn already did them, or did them differently:
/// the first three kinds by name with how often, then how many more.
fn dropped(actions: &[Action]) -> Option<String> {
    let mut kinds: Vec<(String, usize)> = Vec::new();
    for action in actions {
        let name = serde_json::to_value(action)
            .ok()
            .and_then(|value| value["do"].as_str().map(str::to_owned))
            .unwrap_or_default();
        match kinds.iter_mut().find(|(known, _)| *known == name) {
            Some((_, count)) => *count += 1,
            None => kinds.push((name, 1)),
        }
    }
    let more: usize = kinds.iter().skip(3).map(|(_, count)| count).sum();
    let mut named: Vec<String> = kinds
        .iter()
        .take(3)
        .map(|(name, count)| match count {
            1 => format!("`{name}`"),
            _ => format!("`{name}` ({count} times)"),
        })
        .collect();
    if more > 0 {
        named.push(format!("{more} more"));
    }
    (!actions.is_empty()).then(|| {
        format!(
            "Left out of your block: {}. A tool call of this turn already did that, or did it differently, and it stands.",
            named.join(", ")
        )
    })
}

const NOT_BY_BLOCK: &str = "A `tell`, `done` or `ask_user` in your `sugento` block was not done: you have tools, so call `mcp__sugento__send`, `mcp__sugento__report_done` or `mcp__sugento__ask`.";

/// The tools that are given Sugento's server. Gemini takes it from a settings
/// file only, which is not tried yet.
fn has_mcp(provider: Provider) -> bool {
    matches!(provider, Provider::Claude | Provider::Codex)
}

const NO_PROJECT_TOOLS: &str = "Project tools off: needs full access.";

const OLD_ATTEMPT: &str = "This attempt is over, so nothing was recorded.";

/// Said once, when live sessions were switched on for existing projects.
const LIVE_FLIP_NOTICE: &str =
    "Faster replies are now on: agents answer sooner. Turn off in Settings, Speed.";

/// Turns live sessions off for one agent after an error, with one log line.
/// No dialog, no retry; the setting stays on for the other agents.
fn live_fallback(
    off: &mut std::collections::HashSet<(usize, AgentId)>,
    lines: &mut Vec<String>,
    key: (usize, AgentId),
    why: &str,
) {
    if off.insert(key) {
        // One short line: the first line of the reason only.
        let why: String = why.lines().next().unwrap_or("").chars().take(100).collect();
        let line = format!(
            "sugento: live session off for agent {}: {why}; one process per message",
            key.1
        );
        eprintln!("{line}");
        // The release build has no console: the data folder's `live.log`.
        #[cfg(not(test))]
        store::log_line("live.log", &line);
        lines.push(line);
    }
}

/// Said when a resumed chat gave an empty answer to the prompt twice.
const EMPTY_TWICE: &str =
    "The agent gave an empty answer twice, so the message was not run. Write to it to try again.";

/// Adds a line to the agent's next turn without starting a turn for it.
fn agent_note(project: &mut Project, id: AgentId, text: &str) {
    if let Some(agent) = project.agent_mut(id) {
        agent.notes.push(format!("[from system] {text}"));
        agent.push(Who::System, text);
    }
}

/// A card title as one quoted line for an agent's note: no control
/// characters or newlines, cut short, quotes made harmless.
fn quoted(title: &str) -> String {
    let one: String = card_design::clean(title)
        .replace('"', "'")
        .chars()
        .take(80)
        .collect();
    format!("\"{one}\"")
}

/// The newest entry of the orchestrator's chat is about a card when its text
/// names one: it moves to that card's thread, and General gets one quiet
/// line, so nothing is said twice. Other chats and other texts stay as they
/// are.
fn route_to_card(project: &mut Project, to: AgentId, text: &str) {
    let Some(card) = project.card_named(text) else {
        return;
    };
    let title = project
        .cards
        .iter()
        .find(|c| c.id == card)
        .map(|c| c.title.clone())
        .unwrap_or_default();
    let Some(agent) = project.agent_mut(to).filter(|a| a.role == Role::Chief) else {
        return;
    };
    let thread = model::Thread::Card(card);
    let Some(entry) = agent.transcript.last_mut() else {
        return;
    };
    entry.thread = thread;
    agent.reply_thread = thread;
    let title: String = card_design::clean(&title).chars().take(80).collect();
    agent.push(Who::System, format!("Update in card #{card}: {title}"));
}

/// The mail from `to` that a message `from` sends now answers.
fn answers(project: &Project, from: AgentId, to: AgentId) -> Option<MailId> {
    let to = &project.agent(to)?.name;
    project.agent(from)?.heard_from(to)
}

/// Quote data in prompts. Escape sender markers, tool tags and fences even
/// when an agent repeats the quoted text verbatim.
fn quoted_data(text: &str) -> String {
    serde_json::json!(text)
        .to_string()
        .replace('[', "\\u005b")
        .replace('<', "\\u003c")
        .replace('`', "\\u0060")
}

/// Without control characters or ones that reorder or hide text.
fn plain(text: &str) -> String {
    let lines: Vec<String> = text.lines().map(card_design::clean).collect();
    lines.join("\n").trim().to_owned()
}

/// An agent needs a human decision: light it up and move its card.
fn ask_user(project: &mut Project, id: AgentId, text: &str, options: Vec<String>) {
    let text = plain(text);
    let options = options.iter().map(|o| card_design::clean(o));
    let options: Vec<String> = options.filter(|o| !o.is_empty()).collect();
    let question = project.next();
    if let Some(agent) = project.agent_mut(id) {
        agent.needs_user = true;
        question::ask(agent, question, &text, options);
    }
    for card in project.cards.iter_mut().filter(|c| c.worker == id) {
        card.needs_user = true;
        card.needs_label = "Input needed".to_owned();
    }
}

/// A lead asked for a worker: make the card, the agent and the worktree.
#[allow(clippy::too_many_arguments)]
fn spawn_worker(
    project: &mut Project,
    pi: usize,
    lead: AgentId,
    repo: usize,
    title: String,
    task: String,
    branch: Option<String>,
    model: Option<String>,
    issue: Option<u64>,
    start: Option<String>,
) -> Task<Message> {
    // One plain line: the title is quoted in notes to agents.
    let title = card_design::clean(&title);
    let Some(repo_info) = project.repos.get(repo).cloned() else {
        return Task::none();
    };
    // Work started before the columns were set up: its card needs a place.
    if project.columns.is_empty() {
        column_actions::fallback(project);
        if let Some(chief) = project.chief().map(|a| a.id) {
            agent_note(
                project,
                chief,
                "Work started on a board without columns, so the app made Needs you, Working, Review and Done. Rename them to fit this project with `rename_column`, or send `set_columns`.",
            );
        }
        column_actions::tell_leads(project);
    }
    let card_id = project.next();
    let worker_id = project.next();
    let branch = worker_branch(project, repo, branch.as_deref(), &title, card_id);
    let worktree = worker_folder(&repo_info, &branch);
    let spec = model
        .as_deref()
        .and_then(ModelSpec::parse)
        // A lead may name a model without its effort: the saved one counts.
        .and_then(|spec| project.worker_specs.iter().find(|s| s.same_model(&spec)))
        .or_else(|| project.worker_specs.first())
        .cloned()
        .unwrap_or_else(|| project.chief_spec.clone());
    let lead_name = project
        .agent(lead)
        .map(|a| a.name.clone())
        .unwrap_or_default();

    let name = format!("worker:{card_id}");
    let mut worker = Agent::new(
        worker_id,
        name.clone(),
        Role::Worker {
            repo,
            card: card_id,
        },
        spec,
        worktree.clone(),
    );
    worker.ready = false;
    worker.inbox.push_back(match issue {
        Some(number) => {
            format!("[from {lead_name}] Your task (issue #{number}): {title}\n\n{task}")
        }
        None => format!("[from {lead_name}] Your task: {title}\n\n{task}"),
    });
    worker.push(Who::From(lead_name), format!("{title}\n\n{task}"));
    if let Some(entry) = worker.transcript.last_mut() {
        entry.mail = Some(project.new_mail());
    }
    project.agents.push(worker);
    project.cards.push(Card {
        id: card_id,
        repo,
        title: title.clone(),
        branch: branch.clone(),
        worktree: worktree.clone(),
        worker: worker_id,
        issue,
        pr: None,
        kind: Kind::Working,
        label: "Setting up".to_owned(),
        updated: model::now(),
        needs_user: false,
        needs_label: String::new(),
        done: false,
        finished: Some(false),
        last_alert: String::new(),
        fix_attempts: 0,
        merged: false,
        merged_at: 0,
        closed: false,
        reopen_issue: false,
        review: Default::default(),
        told: Vec::new(),
        metrics: metrics::Metrics::start(model::now()),
        design: Default::default(),
        marks: Default::default(),
    });
    agent_note(
        project,
        lead,
        &format!("Started `{name}` for \"{title}\" on branch `{branch}`."),
    );
    let seed = seed::Job::for_repo(&repo_info, project.full_access);
    Task::perform(
        github::add_worktree(repo_info.path, worktree, branch, seed, start),
        move |result| Message::Worktree(pi, card_id, result),
    )
}

fn base_request(project: &Project, item: &queue::Item) -> base::Request {
    let title = card_design::clean(&item.title);
    let branch = worker_branch(
        project,
        item.repo,
        item.branch.as_deref(),
        &title,
        project.next_id + 1,
    );
    let folder = worker_folder(&project.repos[item.repo], &branch);
    base::Request {
        issue: item.issue,
        branch,
        folder,
    }
}

fn worker_folder(repo_info: &model::Repo, branch: &str) -> PathBuf {
    // Worktrees live next to the repo, in one shared folder.
    let repo_slug = rename::slug(&repo_info.name);
    let folder = format!("{repo_slug}-{}", branch.replace('/', "-"));
    repo_info
        .path
        .parent()
        .unwrap_or(&repo_info.path)
        .join(".sugento-worktrees")
        .join(folder)
}

/// The branch of a new worker: the asked name or its title, with the card id
/// added when another card of the repo has that branch.
fn worker_branch(
    project: &Project,
    repo: usize,
    branch: Option<&str>,
    title: &str,
    card_id: u64,
) -> String {
    let branch = model::slug(branch.unwrap_or(title));
    if project
        .cards
        .iter()
        .any(|c| c.repo == repo && c.branch == branch)
    {
        return format!("{branch}-{card_id}");
    }
    branch
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `--big` and `--bench` never start without `--demo`.
    #[test]
    fn the_speed_flags_refuse_to_run_on_real_data() {
        let check = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
            demo::speed_flags_problem(&args)
        };
        assert!(check(&["sugento"]).is_none());
        assert!(check(&["sugento", "--demo"]).is_none());
        assert!(check(&["sugento", "--demo", "--big", "--bench"]).is_none());
        assert!(check(&["sugento", "--big"]).is_some());
        assert!(check(&["sugento", "--bench"]).is_some());
        assert!(check(&["sugento", "--big", "--bench"]).is_some());
        assert!(check(&["sugento", "--demo", "--bench"]).is_some());
    }

    /// The registry is read in place, and finds the same `Path` that
    /// `reg query` prints. A key that is not there gives nothing.
    #[cfg(windows)]
    #[test]
    fn the_registry_path_is_read_without_starting_a_program() {
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        let system = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
        let read = registry_path(HKEY_LOCAL_MACHINE, system).expect("the system Path");
        assert!(read.contains(';'), "{read}");
        let printed = std::process::Command::new("reg")
            .args(["query", &format!(r"HKLM\{system}"), "/v", "Path"])
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&printed.stdout).into_owned();
        let printed = printed.lines().find_map(|l| l.split_once("_SZ")).unwrap().1;
        // `reg query` garbles non-English folder names (the bug this fixes),
        // so only compare when it printed plain text.
        if printed.is_ascii() {
            assert_eq!(read.trim(), printed.trim());
        }
        assert_eq!(
            registry_path(HKEY_CURRENT_USER, r"Software\Sugento\NoSuchKey"),
            None
        );
    }

    /// A click on a link runs one program with the address as one argument,
    /// never a shell, so `&calc.exe` stays part of the address.
    #[test]
    fn a_link_click_runs_one_program_with_the_address_as_one_argument() {
        let mut project = demo::state().projects.remove(0);
        let card = project.cards[0].id;
        let url = "https://example.com/?a=1&calc.exe";
        project.cards[0].design.links = vec![card_design::Link {
            label: "x".into(),
            url: url.into(),
        }];
        let command = link_click_command(&project, card, url).expect("a command");
        let program = command.get_program().to_string_lossy().into_owned();
        let args: Vec<String> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        if cfg!(windows) {
            assert_eq!(program, "rundll32");
            assert_eq!(args, ["url.dll,FileProtocolHandler", url]);
        } else if cfg!(target_os = "macos") {
            assert_eq!((program.as_str(), args), ("open", vec![url.to_owned()]));
        } else {
            assert_eq!((program.as_str(), args), ("xdg-open", vec![url.to_owned()]));
        }
        assert_ne!(program, "cmd");
        // An address that is not on the card, an unknown card and a link that
        // does not pass the check open nothing.
        assert!(link_click_command(&project, card, "https://other.example/").is_none());
        assert!(link_click_command(&project, 99999, url).is_none());
        let bad = "https://example.com/a^b";
        project.cards[0].design.links[0].url = bad.into();
        assert!(link_click_command(&project, card, bad).is_none());
    }

    /// A new app that is kept away from the real data.
    #[test]
    fn lock_notice_is_kept_next_to_other_notices_until_dismissed() {
        let mut app = test_app();
        app.lock_notice = Some("Could not make the lock file".to_owned());
        app.notice = Some("Copied.".to_owned());
        assert!(app.lock_notice.is_some() && app.notice.is_some());
        // Things that clear or replace the normal notice leave it alone.
        app.notice = Some("GitHub: down".to_owned());
        app.notice = None;
        assert!(app.lock_notice.is_some());
        let _ = app.update(Message::DismissLockNotice);
        assert!(app.lock_notice.is_none());
    }

    fn plain_git(folder: &Path, args: &[&str]) {
        let done = safe_git::plain_for_tests(folder)
            .args(args)
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .output()
            .unwrap();
        assert!(done.status.success(), "{args:?}: {done:?}");
    }

    /// The one-time flip is said once: on the first start with a v0.11.10 file,
    /// not on the second, and not on a fresh install.
    #[test]
    fn the_live_flip_is_said_on_the_first_start_only() {
        let _ = test_app();
        let path = store::folder().unwrap().join("state.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, include_str!("testdata/state-0.11.10.json")).unwrap();
        let first = App::boot().0;
        assert_eq!(first.notice.as_deref(), Some(LIVE_FLIP_NOTICE));
        assert!(first.state.projects.iter().all(|p| p.live_session));
        let second = App::boot().0;
        assert_ne!(second.notice.as_deref(), Some(LIVE_FLIP_NOTICE));
        // A fresh install: no file, nothing said.
        std::fs::remove_file(&path).unwrap();
        let fresh = App::boot().0;
        assert_ne!(fresh.notice.as_deref(), Some(LIVE_FLIP_NOTICE));
    }

    /// Starting the app records and pins each repo's GitHub repo, saves the
    /// record at once, and never reads the remote again: a repo recorded as
    /// having none stays so even if an agent adds an origin later. Fails if
    /// `pin_repos` is taken out of `boot`.
    #[test]
    fn starting_the_app_records_pins_and_saves_each_repos_github() {
        let _ = test_app();
        let root = std::env::temp_dir().join(format!("sugento-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (with, without) = (root.join("with"), root.join("without"));
        for folder in [&with, &without] {
            std::fs::create_dir_all(folder).unwrap();
            plain_git(folder, &["init", "-q"]);
        }
        plain_git(
            &with,
            &[
                "config",
                "remote.origin.url",
                "https://github.com/octo/real.git",
            ],
        );
        let repo = |name: &str, path: &Path| Repo {
            name: name.to_owned(),
            path: path.to_path_buf(),
            seed_folders: Vec::new(),
            seed_off: false,
            seed_from_workers: false,
            managed_seed: false,
            max_workers: 0,
            mcp_approved: None,
            claude_approved: Default::default(),
            github: None,
        };
        let mut project = demo::state().projects.remove(0);
        project.repos = vec![repo("with", &with), repo("without", &without)];
        let state = State {
            projects: vec![project],
            ..Default::default()
        };
        assert!(store::save(&state));
        let mut app = App::boot().0;
        // Boot looks at no remote itself: the look runs off the UI thread and
        // its answer arrives as a message.
        assert!(
            app.state.projects[0]
                .repos
                .iter()
                .all(|r| r.github.is_none())
        );
        // Until the look is back, both folders are pinned to none: `gh` is refused.
        for folder in [&with, &without] {
            let command = safe_git::gh(folder);
            let args: Vec<_> = command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(args, ["--sugento-refused-no-recorded-github-repo"]);
        }
        let found = look_origins(vec![with.clone(), without.clone()]);
        assert!(app.origins_known(found));
        app.save();
        let repos = &app.state.projects[0].repos;
        assert_eq!(repos[0].github.as_deref(), Some("octo/real"));
        // "Looked, no GitHub repo" is a saved value, not "never looked".
        assert_eq!(repos[1].github.as_deref(), Some(""));
        // The record is already on disk.
        let saved = store::load();
        assert_eq!(
            saved.projects[0].repos[0].github.as_deref(),
            Some("octo/real")
        );
        assert_eq!(saved.projects[0].repos[1].github.as_deref(), Some(""));
        // `gh` is told the repo and the host; the repo with none is refused.
        let told = safe_git::gh(&with);
        let value = told
            .get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new("GH_REPO"))
            .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()));
        assert_eq!(value.as_deref(), Some("github.com/octo/real"));
        assert!(
            safe_git::gh(&without)
                .get_args()
                .any(|a| a.to_string_lossy().contains("refused"))
        );
        // An agent adds a hostile origin, the app restarts: nothing changes.
        plain_git(
            &without,
            &[
                "config",
                "remote.origin.url",
                "https://github.com/victim/repo.git",
            ],
        );
        let again = App::boot().0;
        // Already recorded: nothing is looked at, nothing changes.
        assert_eq!(again.state.projects[0].repos[1].github.as_deref(), Some(""));
        assert!(
            safe_git::gh(&without)
                .get_args()
                .any(|a| a.to_string_lossy().contains("refused"))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A repo the app just made is recorded as having no GitHub repo and
    /// pinned at once: an origin an agent adds in the same session does not
    /// make `gh` act on it. Control: the app's own `gh repo create` is not
    /// refused there.
    #[test]
    fn a_new_local_repo_refuses_gh_at_once_even_after_an_origin_is_added() {
        let root = std::env::temp_dir().join(format!("sugento-fresh-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let folder = root.join("fresh");
        std::fs::create_dir_all(&folder).unwrap();
        plain_git(&folder, &["init", "-q"]);
        let mut project = demo::state().projects.remove(0);
        let _ = attach_repo(
            &mut project,
            "fresh".to_owned(),
            folder.clone(),
            Some(String::new()),
        );
        assert_eq!(project.repos.last().unwrap().github.as_deref(), Some(""));
        let refused = |c: &std::process::Command| {
            c.get_args()
                .any(|a| a.to_string_lossy().contains("refused"))
        };
        assert!(refused(&safe_git::gh(&folder)));
        // An agent adds a hostile origin; still refused in this session.
        plain_git(
            &folder,
            &[
                "config",
                "remote.origin.url",
                "https://github.com/victim/repo.git",
            ],
        );
        assert!(refused(&safe_git::gh(&folder)));
        // Control: the app's own `gh repo create` is let through.
        assert!(!refused(&safe_git::gh_for_create(&folder)));
        let _ = std::fs::remove_dir_all(root);
    }

    pub(crate) fn test_app() -> App {
        static HOME: std::sync::Once = std::sync::Once::new();
        HOME.call_once(|| {
            let home = std::env::temp_dir().join(format!("sugento-test-{}", std::process::id()));
            unsafe { std::env::set_var("SUGENTO_HOME", &home) };
        });
        // Each test has its own folder, so saves never meet: on Windows a save
        // that renames onto a file another test is reading is denied.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let own = std::env::temp_dir().join(format!(
            "sugento-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        store::TEST_FOLDER.with(|folder| *folder.borrow_mut() = Some(store::TestFolder(own)));
        let mut app = App::boot().0;
        // Start empty.
        app.state = Default::default();
        app.selected = None;
        app.turns.clear();
        // The demo's repos are not real: queued tasks start at once.
        app.check_bases = false;
        app
    }

    /// An app with the demo's chief and leads, one queued task and no cards.
    fn queue_app(repo: usize) -> App {
        let mut app = test_app();
        let mut project = demo::state().projects.remove(0);
        project.cards.clear();
        project
            .agents
            .retain(|a| matches!(a.role, Role::Chief | Role::Lead { .. }));
        project.queue = vec![queue::Item {
            repo,
            issue: 7,
            title: "t".to_owned(),
            ..Default::default()
        }];
        app.state.projects = vec![project];
        app
    }

    #[test]
    fn two_refused_sets_wake_the_orchestrator_and_then_make_columns() {
        let mut app = queue_app(0);
        app.state.projects[0].columns.clear();
        let chief = app.state.projects[0].chief().unwrap().id;
        for _ in 0..2 {
            let bad = actions::Action::SetColumns {
                columns: Vec::new(),
            };
            let _ = app.apply_actions(0, chief, vec![bad]);
        }
        let project = &app.state.projects[0];
        assert_eq!(project.column_title(model::Kind::Working), "Working");
        let inbox = &project.agent(chief).unwrap().inbox;
        assert!(
            inbox
                .iter()
                .any(|m| m.contains("`set_columns` was refused"))
        );
        assert!(inbox.iter().any(|m| m.contains("The app made the columns")));
        let lead = project.lead_of(0).unwrap();
        assert!(
            lead.notes
                .iter()
                .any(|n| n.contains("Needs you (needs-user)"))
        );
    }

    #[test]
    fn work_on_a_board_without_columns_still_gets_a_place() {
        let mut app = queue_app(0);
        app.state.projects[0].columns.clear();
        let _ = app.start_queued(0);
        let project = &app.state.projects[0];
        assert!(!project.cards.is_empty());
        assert!(project.column_for(&project.cards[0]).is_some());
    }

    #[test]
    fn a_new_project_has_no_columns_yet() {
        let repo = std::env::temp_dir().join(format!("sugento-new-{}", std::process::id()));
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let form = Form {
            name: "p".to_owned(),
            repos: vec![repo.display().to_string()],
            ..Form::default()
        };
        let project = build_project(&form).unwrap();
        std::fs::remove_dir_all(repo).unwrap();
        assert!(project.columns.is_empty());
    }

    #[test]
    fn a_queued_task_is_started_only_once() {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        let _ = app.start_queued(0);
        let project = &app.state.projects[0];
        assert_eq!(project.cards.len(), 1);
        assert_eq!(project.queue[0].card, Some(project.cards[0].id));
    }

    #[test]
    fn a_closed_card_runs_nothing_until_retry() {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        app.state.current = Some(0);
        let id = app.state.projects[0].cards[0].worker;
        app.state.projects[0].cards[0].closed = true;
        app.state.projects[0].cards[0].merged = true;
        app.state.projects[0].agent_mut(id).unwrap().ready = true;

        let cwd = app.state.projects[0].agent(id).unwrap().cwd.clone();
        app.missing.insert(cwd.clone(), 0);
        app.state.projects[0].deliver(id, "lead:web", "hello");
        let _ = app.after_change(0);
        assert!(!app.state.projects[0].agent(id).unwrap().busy);

        let _ = app.update(Message::Retry(id));
        let project = &app.state.projects[0];
        assert!(!project.cards[0].closed && !project.cards[0].merged);
        // Its folder is made first; the message waits for it.
        let agent = project.agent(id).unwrap();
        assert!(!agent.ready && !agent.inbox.is_empty());
        assert!(!app.missing.contains_key(&cwd));
    }

    #[test]
    fn shipping_a_closed_card_keeps_its_chat() {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        let card = &mut app.state.projects[0].cards[0];
        let (id, worker) = (card.id, card.worker);
        card.closed = true;
        card.merged = true;
        let said = app.state.projects[0]
            .agent(worker)
            .unwrap()
            .transcript
            .len();

        app.ship_card(0, id);
        let project = &mut app.state.projects[0];
        assert_eq!(project.agent(worker).unwrap().transcript.len(), said);
        assert!(project.cards[0].closed);
    }

    /// An app with one idle worker whose task arrived long ago.
    fn merged_app() -> (App, u64, AgentId) {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        let project = &mut app.state.projects[0];
        let (card, worker) = (project.cards[0].id, project.cards[0].worker);
        let agent = project.agent_mut(worker).unwrap();
        agent.ready = true;
        agent.inbox.clear();
        agent.transcript.iter_mut().for_each(|e| e.at = 1);
        agent.turn_ended = 2;
        (app, card, worker)
    }

    fn found(work: keep::Work, other_pr: Option<u64>) -> Merged {
        Merged {
            pr: PrInfo {
                number: 5,
                branch: "b".to_owned(),
                state: "MERGED".to_owned(),
                review: String::new(),
                mergeable: String::new(),
                checks_total: 0,
                checks_passed: 0,
                checks_failed: 0,
            },
            work,
            other_pr,
            started: 10,
        }
    }

    #[test]
    fn a_merged_card_ships_only_a_worker_with_nothing_left() {
        let kept = [
            (keep::Work::Unpushed, None, false, "has unpushed work"),
            (
                keep::Work::Unknown,
                None,
                false,
                "its folder could not be checked",
            ),
            (keep::Work::None, Some(6), false, "still has PR #6 open"),
            (keep::Work::None, None, true, "has unread messages"),
        ];
        for (work, other, mail, why) in kept {
            let (mut app, card, worker) = merged_app();
            if mail {
                app.state.projects[0].deliver(worker, "system", "look");
                // Stopped by the user: it is kept, but nothing starts it.
                resume::user_stopped(app.state.projects[0].agent_mut(worker).unwrap());
            }
            let _ = app.on_merged(0, card, found(work, other));
            let project = &app.state.projects[0];
            let line = format!("PR #5 merged; {why}");
            assert_eq!(project.agent(worker).unwrap().kept, line);
            assert!(!project.agent(worker).unwrap().busy);
            // Shipped at once; the kept folder is only a note on it.
            assert_eq!(project.cards[0].label, line);
            assert_eq!(project.cards[0].kind, Kind::Shipped);
        }

        let (mut app, card, worker) = merged_app();
        let _ = app.on_merged(0, card, found(keep::Work::None, None));
        let project = &app.state.projects[0];
        assert!(project.agent(worker).is_none() && project.cards[0].merged);

        // A message to it is answered in plain words.
        let lead = project.lead_of(0).unwrap().id;
        let tell = actions::Action::Tell {
            to: format!("worker:{card}"),
            text: "more".into(),
            now: false,
        };
        let _ = app.apply_actions(0, lead, vec![tell]);
        let notes = &app.state.projects[0].agent(lead).unwrap().notes;
        assert_eq!(
            notes.last().unwrap(),
            &format!(
                "[from system] worker:{card} finished when PR #5 merged; start a new worker to continue."
            )
        );
    }

    #[test]
    fn a_hand_rename_is_saved_only_when_it_passes_and_a_reset_asks_first() {
        let mut app = test_app();
        app.state = demo::state();
        app.state.current = Some(0);
        let _ = app.update(Message::OpenSettings);
        let first = app.state.projects[0].columns[0].clone();
        let taken = app.state.projects[0].columns[1].name.clone();
        let typed = |app: &App| {
            app.settings
                .as_ref()
                .unwrap()
                .column_names
                .get(&first.id)
                .cloned()
        };

        for refused in ["", &taken] {
            let _ = app.update(Message::LaneTitle(first.id, refused.to_owned()));
            let _ = app.update(Message::LaneRename(first.id));
            assert_eq!(app.state.projects[0].columns[0].name, first.name);
            assert_eq!(typed(&app).as_deref(), Some(refused));
            assert!(app.notice.take().unwrap().starts_with("Not renamed"));
        }
        let _ = app.update(Message::LaneTitle(first.id, "Making it".to_owned()));
        let _ = app.update(Message::LaneRename(first.id));
        assert_eq!(app.state.projects[0].columns[0].name, "Making it");
        assert_eq!(typed(&app), None);

        let _ = app.update(Message::LanesReset);
        assert_eq!(app.state.projects[0].columns[0].name, "Making it");
        let _ = app.update(Message::LanesReset);
        assert_ne!(app.state.projects[0].columns[0].name, "Making it");
    }

    #[test]
    fn data_from_before_the_profile_loads_and_takes_the_answer() {
        let mut state = serde_json::to_value(demo::state()).unwrap();
        state.as_object_mut().unwrap().remove("profile");
        for project in state["projects"].as_array_mut().unwrap() {
            project.as_object_mut().unwrap().remove("profile");
        }
        let mut app = test_app();
        app.state = serde_json::from_value(state).unwrap();
        assert_eq!(app.state.profile, None);
        assert_eq!(app.state.projects[0].profile, model::Profile::Auto);

        let _ = app.update(Message::SetProfile(model::Profile::NotCoder));
        assert_eq!(app.state.profile, Some(model::Profile::NotCoder));
        assert!(
            app.state
                .projects
                .iter()
                .all(|p| p.profile == model::Profile::NotCoder)
        );
    }

    #[test]
    fn the_suggest_action_makes_one_short_line_for_the_turns_thread() {
        let (mut app, _, worker) = merged_app();
        let long = format!("Line one\n\u{202e}line two {}", "x".repeat(300));
        let suggest = |text: &str| Action::Suggest { text: text.into() };
        let _ = app.apply_actions(0, worker, vec![suggest(&long)]);
        let agent = app.state.projects[0].agent(worker).unwrap();
        let (thread, words) = agent.suggestion.clone().expect("a suggestion");
        assert_eq!(thread, agent.turn_thread);
        assert!(!words.contains('\n') && !words.contains('\u{202e}'));
        assert!(words.starts_with("Line one line two"));
        assert_eq!(words.chars().count(), 200);
        // Empty text clears it.
        let _ = app.apply_actions(0, worker, vec![suggest("  ")]);
        assert!(
            app.state.projects[0]
                .agent(worker)
                .unwrap()
                .suggestion
                .is_none()
        );
    }

    #[test]
    fn a_suggested_column_is_only_mail_from_a_lead() {
        let (mut app, _, worker) = merged_app();
        let project = &mut app.state.projects[0];
        let chief = project.chief().unwrap().id;
        let lead = project.lead_of(0).unwrap().id;
        let agent = project.agent_mut(chief).unwrap();
        agent.inbox.clear();
        (agent.busy, agent.ready) = (false, true);
        resume::user_stopped(agent);
        let board = project.columns.clone();
        let idea = || Action::SuggestColumn {
            spec: column_actions::Spec {
                name: "Releasing".to_owned(),
                meaning: "The release is being built.".to_owned(),
                kind: "done".to_owned(),
            },
            why: "Releases take an hour.".to_owned(),
        };

        let _ = app.apply_actions(0, worker, vec![idea()]);
        let _ = app.apply_actions(0, chief, vec![idea()]);
        assert!(app.state.projects[0].suggested.is_empty());

        let _ = app.apply_actions(0, lead, vec![idea()]);
        let _ = app.apply_actions(0, lead, vec![idea()]);
        let project = &app.state.projects[0];
        assert_eq!(project.columns, board);
        assert_eq!(project.agent(chief).unwrap().inbox.len(), 1);
        let _ = app.pump(0, None);
        assert!(!app.turns.contains_key(&(0, chief)));
        assert!(app.state.projects[0].agent(chief).unwrap().stopped_by_user);
    }

    #[test]
    fn an_ended_task_is_not_started_again_by_the_app() {
        let (mut app, card, worker) = merged_app();
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        let finish = Action::FinishCard {
            card,
            outcome: card_tools::Outcome::Cancelled,
            column: None,
            summary: "not needed".to_owned(),
        };
        let _ = app.apply_actions(0, lead, vec![finish]);
        let project = &mut app.state.projects[0];
        assert!(project.cards[0].marks.ended.is_some());
        assert!(project.queue[0].cancelled);

        let address = project.agent(worker).unwrap().name.clone();
        let tell = Action::Tell {
            to: address,
            text: "go on".to_owned(),
            now: false,
        };
        let _ = app.apply_actions(0, lead, vec![tell]);
        let project = &mut app.state.projects[0];
        assert!(project.agent(worker).unwrap().inbox.is_empty());
        project.deliver(worker, "system", "fix the checks");
        let _ = app.pump(0, None);
        assert!(!app.turns.contains_key(&(0, worker)));

        // The user may still talk to it.
        app.state.projects[0].deliver(worker, "user", "why?");
        let _ = app.pump(0, None);
        assert!(app.turns.contains_key(&(0, worker)));
    }

    #[test]
    fn an_ended_card_takes_no_alert_review_or_slot() {
        let (mut app, card, worker) = merged_app();
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        // Ended before its folder was made.
        app.state.projects[0].agent_mut(worker).unwrap().ready = false;
        let finish = Action::FinishCard {
            card,
            outcome: card_tools::Outcome::Failed,
            column: None,
            summary: "no".to_owned(),
        };
        let _ = app.apply_actions(0, lead, vec![finish]);
        let mut pr = found(keep::Work::None, None).pr;
        pr.branch = app.state.projects[0].cards[0].branch.clone();
        pr.state = "OPEN".to_owned();
        let _ = app.on_prs(0, 0, std::slice::from_ref(&pr));
        let project = &mut app.state.projects[0];
        let agent = project.agent_mut(worker).unwrap();
        agent.ready = true;
        assert!(agent.inbox.is_empty());
        assert!(!review::wants_look(
            &project.cards[0],
            project.agent(worker)
        ));
        // A failing check asks nobody to fix it.
        pr.checks_total = 1;
        pr.checks_failed = 1;
        let _ = app.on_prs(0, 0, &[pr]);
        let project = &app.state.projects[0];
        assert!(project.agent(worker).unwrap().inbox.is_empty());
        assert_eq!(project.cards[0].fix_attempts, 0);
    }

    /// A merged card whose worker was kept, and one look at its folder.
    fn kept_then_looked_at(folder: PathBuf, work: keep::Work) -> (App, u64, AgentId) {
        let (mut app, card, worker) = merged_app();
        let repo = app.state.projects[0].cards[0].repo;
        app.state.projects[0].repos[repo].path = std::env::temp_dir();
        app.state.projects[0].cards[0].worktree = folder.clone();
        let _ = app.on_merged(0, card, found(work, None));
        assert!(!app.state.projects[0].agent(worker).unwrap().kept.is_empty());
        // The folder was already missed on an earlier look.
        app.missing.insert(folder, 0);
        let seen = status::folders(&app.state.projects[0])
            .into_iter()
            .map(|(folder, repo)| {
                let found = status::look(&folder, &repo);
                (folder, found)
            })
            .collect();
        let _ = app.on_folders(seen);
        (app, card, worker)
    }

    #[test]
    fn a_kept_worker_whose_folder_was_deleted_closes_by_the_missing_folder_rule() {
        let gone = std::env::temp_dir().join("sugento-keep-no-such-folder");
        let (app, card, worker) = kept_then_looked_at(gone, keep::Work::Unknown);
        let project = &app.state.projects[0];
        let found = project.cards.iter().find(|c| c.id == card).unwrap();
        assert!(found.closed);
        // Its task was already marked merged when the worker was kept, so no
        // item is left to start or to cancel.
        let issue = found.issue.unwrap();
        let items: Vec<_> = project.queue.iter().filter(|i| i.issue == issue).collect();
        assert!(!items.is_empty() && items.iter().all(|i| i.merged && !i.cancelled));
        // The worker and its chat stay.
        assert!(project.agent(worker).is_some());
    }

    #[test]
    fn a_kept_worker_whose_folder_is_there_is_never_closed() {
        let there = std::env::temp_dir();
        let (app, card, worker) = kept_then_looked_at(there, keep::Work::Unpushed);
        let project = &app.state.projects[0];
        assert!(!project.cards.iter().find(|c| c.id == card).unwrap().closed);
        assert_eq!(
            project.agent(worker).unwrap().kept,
            "PR #5 merged; has unpushed work"
        );
    }

    #[test]
    fn an_ended_card_shows_its_outcome_and_then_travels() {
        for outcome in [card_tools::Outcome::Success, card_tools::Outcome::Cancelled] {
            let (mut app, card, _) = merged_app();
            app.state.current = Some(0);
            app.watch_cards();
            let lead = app.state.projects[0].lead_of(0).unwrap().id;
            let finish = Action::FinishCard {
                card,
                outcome,
                column: None,
                summary: "x".to_owned(),
            };
            let _ = app.apply_actions(0, lead, vec![finish]);
            app.state.projects[0].refresh_cards();
            app.watch_cards();
            // First it stays where it was; only a success is celebrated.
            assert!(app.hops().is_empty());
            let cheered = outcome == card_tools::Outcome::Success;
            assert_eq!(app.cheers().len(), usize::from(cheered));
            assert_eq!(app.arrive(card), 0.0);
            // Then it is on its way.
            let hold = Left::Ended(outcome).hold() + 0.1;
            app.ghosts[0].at -= Duration::from_secs_f32(hold);
            assert!(app.cheers().is_empty());
            assert!(matches!(app.hops()[..], [(.., Left::Ended(left))] if left == outcome));
        }
    }

    #[test]
    fn remove_confirmation_belongs_to_one_open_card_and_is_consumed_once() {
        let (mut app, card, worker) = merged_app();
        app.state.current = Some(0);
        app.popup = Some((card, Instant::now()));
        let _ = app.update(Message::CancelCard(card));
        let _ = app.update(Message::AskRemove(Some(card)));
        assert_eq!(app.cancel_ask, None);
        assert_eq!(app.remove_ask, Some(card));
        let _ = app.update(Message::Escape);
        assert_eq!(app.remove_ask, None);
        assert_eq!(app.popup.unwrap().0, card);
        let _ = app.update(Message::DismissCard(card));
        assert!(app.state.projects[0].agent(worker).is_some());
        let _ = app.update(Message::AskRemove(Some(card)));
        let _ = app.update(Message::ChatWith(worker));
        let _ = app.update(Message::OpenCard(card));
        assert_eq!(app.remove_ask, None);
        let _ = app.update(Message::AskRemove(Some(card)));
        let _ = app.update(Message::DismissCard(card));
        assert!(app.state.projects[0].agent(worker).is_none());
        assert_eq!(app.remove_ask, None);
        app.popup = Some((card + 1, Instant::now()));
        let _ = app.update(Message::DismissCard(card));
        assert_eq!(app.popup.unwrap().0, card + 1);
    }

    #[test]
    fn rapid_moves_replace_only_the_same_cards_flight() {
        let mut app = test_app();
        app.demo = true;
        app.state = crate::demo::state();
        app.state.current = Some(0);
        let project = &mut app.state.projects[0];
        project.cards.truncate(2);
        for card in &mut project.cards {
            card.marks = Default::default();
            card.kind = Kind::Working;
        }
        let first = project.cards[0].id;
        app.watch_cards();
        for card in &mut app.state.projects[0].cards {
            card.kind = Kind::InReview;
        }
        app.watch_cards();
        assert_eq!(app.hops().len(), 2);
        let card = &mut app.state.projects[0].cards[0];
        card.kind = Kind::Working;
        card.title = "Changed".into();
        card.design.emoji.clear();
        app.watch_cards();
        assert_eq!(app.hops().len(), 2);
        let title = app.fly_title(first, 180.0, |s, _| s.to_owned()).unwrap();
        assert_eq!(&*title, "Changed");

        let _ = app.update(Message::Resized(iced::Size::ZERO));
        assert!(app.hops().is_empty());
        let _ = app.update(Message::Resized(iced::Size::new(1100.0, 700.0)));
        assert_eq!(app.arrive(first), 1.0);
        app.state.projects[0].cards[0].kind = Kind::InReview;
        app.watch_cards();
        assert_eq!(app.hops().len(), 1);
        let _ = app.update(Message::ToggleMotion);
        assert!(app.hops().is_empty());
        app.state.projects[0].cards[0].kind = Kind::Working;
        app.watch_cards();
        assert!(app.hops().is_empty());
        assert_eq!(app.arrive(first), 1.0);
    }

    #[test]
    fn a_flying_cards_title_is_cut_once_not_on_every_frame() {
        let (mut app, card, _) = merged_app();
        app.state.current = Some(0);
        app.watch_cards();
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        let finish = Action::FinishCard {
            card,
            outcome: card_tools::Outcome::Cancelled,
            column: None,
            summary: "x".to_owned(),
        };
        let _ = app.apply_actions(0, lead, vec![finish]);
        app.state.projects[0].refresh_cards();
        app.watch_cards();
        let cuts = std::cell::Cell::new(0);
        let fit = |title: &str, room: f32| {
            cuts.set(cuts.get() + 1);
            format!("{title} cut to {room}")
        };
        // Every board rebuild and frame of the flight asks again; only the
        // first one cuts the title.
        let first = app.fly_title(card, 180.2, fit).unwrap();
        for _ in 0..60 {
            let again = app.fly_title(card, 180.4, fit).unwrap();
            assert!(std::sync::Arc::ptr_eq(&first, &again));
        }
        assert_eq!(cuts.get(), 1);
        assert!(first.ends_with("cut to 180"));
        // The old lane is wider than the flight: cut once for it too.
        let lane = app.fly_title(card, 230.0, fit).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&first, &lane));
        let _ = app.fly_title(card, 180.0, fit);
        let _ = app.fly_title(card, 230.0, fit);
        assert_eq!(cuts.get(), 2);
        // A card that is not flying has no flying title.
        assert!(app.fly_title(card + 1000, 180.0, fit).is_none());
    }

    #[test]
    fn removing_a_card_with_unpushed_work_warns_first() {
        let (mut app, card, worker) = merged_app();
        app.state.current = Some(0);
        let _ = app.update(Message::RemoveChecked(0, card, true));
        let project = &app.state.projects[0];
        assert!(project.agent(worker).unwrap().remove_warned);
        assert!(project.cards[0].label.contains("Unpushed work"));
        app.popup = Some((card, Instant::now()));
        let _ = app.update(Message::AskRemove(Some(card)));
        let _ = app.update(Message::DismissCard(card));
        assert!(app.state.projects[0].cards.is_empty());
    }

    #[test]
    fn data_saved_before_workers_could_be_kept_loads() {
        let (app, _, worker) = merged_app();
        let mut saved = serde_json::to_value(app.state.projects[0].agent(worker).unwrap()).unwrap();
        let fields = saved.as_object_mut().unwrap();
        fields.remove("turn_ended");
        fields.remove("kept");
        let agent: Agent = serde_json::from_value(saved).unwrap();
        assert!(agent.kept.is_empty() && agent.turn_ended == 0);
    }

    #[test]
    fn what_is_refused_is_said_in_the_chat_and_the_next_turn() {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        let worker = app.state.projects[0].cards[0].worker;
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        let chief = app.state.projects[0].chief().unwrap().id;
        // Starting the worker left a note for the lead.
        app.state.projects[0].agent_mut(lead).unwrap().notes.clear();
        let tell = |to: &str| Action::Tell {
            to: to.to_owned(),
            text: "hi".into(),
            now: false,
        };
        let refused = |app: &mut App, from: AgentId, action: Action| {
            let _ = app.apply_actions(0, from, vec![action]);
            let agent = app.state.projects[0].agent_mut(from).unwrap();
            let note = agent.notes.pop()?;
            let line = agent.transcript.last().unwrap();
            assert_eq!(line.who, Who::System);
            assert_eq!(note, format!("[from system] {}", line.text));
            Some(line.text.clone())
        };
        // A worker may answer the orchestrator; a lead may write to another.
        assert_eq!(refused(&mut app, worker, tell("chief")), None);
        let project = &app.state.projects[0];
        let other = project.lead_of(1).unwrap().name.clone();
        assert_eq!(refused(&mut app, lead, tell(&other)), None);
        let peer = app.state.projects[0].lead_of(1).unwrap();
        assert!(peer.inbox.iter().any(|mail| mail.ends_with("] hi")));
        let own = app.state.projects[0].agent(lead).unwrap().name.clone();
        let why = refused(&mut app, lead, tell(&own)).unwrap();
        assert!(why.starts_with("There is no agent"), "{why}");
        // These did nothing without a word before.
        let report = Action::Report { text: "x".into() };
        assert!(refused(&mut app, chief, report).is_some());
        let done = Action::Done {
            summary: "x".into(),
        };
        assert!(refused(&mut app, lead, done.clone()).is_some());
        assert_eq!(refused(&mut app, worker, tell(&own)), None);

        // The user's Stop wins over anything in the block.
        app.stop_by_user(0, worker);
        let why = refused(&mut app, worker, done).unwrap();
        assert!(why.starts_with("The user stopped you"), "{why}");
        assert!(!app.state.projects[0].cards[0].done);
    }

    #[test]
    fn telling_the_lead_means_waiting_for_the_lead() {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        let project = &mut app.state.projects[0];
        let worker = project.cards[0].worker;
        let lead = project.lead_of(0).unwrap().name.clone();
        let agent = project.agent_mut(worker).unwrap();
        agent.ready = true;
        agent.inbox.clear();
        let tell = actions::Action::Tell {
            to: lead.clone(),
            text: "Which API?".into(),
            now: false,
        };
        let _ = app.apply_actions(0, worker, vec![tell]);
        let project = &app.state.projects[0];
        assert!(matches!(
            status::of_card(project, &project.cards[0]),
            status::State::WaitingFor { name, .. } if name == lead
        ));
    }

    #[test]
    fn a_report_finishes_the_task_for_good() {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        let worker = app.state.projects[0].cards[0].worker;
        let report = actions::Action::Report {
            text: "All done.".into(),
        };
        let _ = app.apply_actions(0, worker, vec![report]);
        // A later turn forgets the report, not that the task is finished.
        let project = &mut app.state.projects[0];
        let agent = project.agent_mut(worker).unwrap();
        agent.reported = false;
        agent.ready = true;
        agent.inbox.clear();
        let state = status::of_card(project, &project.cards[0]);
        assert!(!state.needs_you());
        assert_eq!(project.cards[0].finished, Some(true));
    }

    #[test]
    fn a_bad_repo_starts_nothing_and_shows_why() {
        let mut app = queue_app(9);
        let _ = app.start_queued(0);
        let project = &app.state.projects[0];
        assert!(project.cards.is_empty());
        assert_eq!(
            queue::blocked(project, &project.queue[0]).as_deref(),
            Some("its repo is not in this project")
        );
    }

    /// Fails the folder setup of the newest card.
    fn fail_newest(app: &mut App) -> u64 {
        let card = app.state.projects[0].cards.last().unwrap().id;
        let _ = app.on_worktree(0, card, Err("no".to_owned()));
        card
    }

    /// The lead's mail that says the breaker opened.
    fn breaker_mail(app: &App) -> usize {
        let lead = app.state.projects[0].lead_of(0).unwrap();
        let mail = lead.transcript.iter().filter(|e| e.who == Who::System);
        mail.filter(|e| e.text.contains("failed 3 times")).count()
    }

    #[test]
    fn escape_stops_only_when_pressed_twice_in_time() {
        let mut app = test_app();
        app.state.projects = vec![demo::state().projects.remove(0)];
        app.state.current = Some(0);
        app.state.chat_open = true;
        let id = app.state.projects[0].agents[0].id;
        app.selected = Some(id);
        app.state.projects[0].agents[0].busy = true;
        let busy = |app: &App| app.state.projects[0].agents[0].busy;
        let _ = app.update(Message::Escape);
        assert!(busy(&app) && app.stop_armed(id));
        // Too late: this one only starts over.
        app.escaped = Some((id, Instant::now() - ESC_AGAIN));
        let _ = app.update(Message::Escape);
        assert!(busy(&app));
        let _ = app.update(Message::Escape);
        assert!(!busy(&app) && !app.stop_armed(id));
    }

    #[test]
    fn three_failed_attempts_open_the_breaker() {
        let mut app = queue_app(0);
        app.state.projects[0].queue[0].task = "do it".to_owned();
        let _ = app.start_queued(0);
        let first = fail_newest(&mut app);
        // A failed attempt starts the task again, with a new id.
        let item = &app.state.projects[0].queue[0];
        assert_eq!((item.failed, app.state.projects[0].cards.len()), (1, 1));
        assert_ne!(item.card, Some(first));
        // A late answer for the old attempt changes nothing.
        let _ = app.on_worktree(0, first, Err("late".to_owned()));
        assert_eq!(app.state.projects[0].queue[0].failed, 1);

        fail_newest(&mut app);
        let last = fail_newest(&mut app);
        let _ = app.start_queued(0);
        let project = &app.state.projects[0];
        assert_eq!(project.queue[0].failed, 3);
        assert_eq!(project.queue[0].card, Some(last));
        assert_eq!(project.cards.len(), 1);
        assert_eq!(breaker_mail(&app), 1);
        let worker = project.agent(project.cards[0].worker).unwrap();
        let state = status::of_card(project, &project.cards[0]);
        assert!(worker.error.contains("failed 3 times"));
        // The card says why, also after a restart: the reason is saved.
        assert!(
            worker
                .error
                .contains("Last reason: Could not make its folder: no.")
        );
        assert_eq!(
            project.queue[0].last_failure,
            "Could not make its folder: no"
        );
        assert_eq!(state.attention(), Some(status::Attention::Problem));
        let error = worker.error.clone();
        let id = worker.id;
        let _ = app.on_worktree(0, last, Err("again".to_owned()));
        assert_eq!(breaker_mail(&app), 1);
        assert_eq!(app.state.projects[0].agent(id).unwrap().error, error);
        app.state.current = Some(0);
        let _ = app.retry(id);
        let item = &app.state.projects[0].queue[0];
        assert_eq!((item.failed, item.last_failure.as_str()), (0, ""));
    }

    #[test]
    fn a_folder_is_removed_only_while_its_card_still_wants_it() {
        let mut app = queue_app(0);
        app.state.projects[0].queue[0].task = "do it".to_owned();
        let _ = app.start_queued(0);
        let project = &mut app.state.projects[0];
        let (card, worker) = (project.cards[0].id, project.cards[0].worker);
        let lead = project.lead_of(0).unwrap().id;
        project.agent_mut(worker).unwrap().busy = false;
        let folder = project.cards[0].worktree.clone();
        let tidy = |why| Tidy {
            repo: PathBuf::from("r"),
            worktree: folder.clone(),
            branch: "b".into(),
            title: "t".into(),
            why,
            pr: None,
            seed_running: false,
            seed_off: false,
            seed_list: vec!["target".into()],
        };
        let cancelled = tidy(TidyWhy::Cancelled);
        // Not ended: nothing asked for it.
        assert!(!cancelled.wanted(project, card));
        card_tools::finish(
            project,
            lead,
            card,
            card_tools::Outcome::Cancelled,
            None,
            "x",
        )
        .unwrap();
        assert!(cancelled.wanted(project, card));
        // Reopened during the wait: the folder stays.
        card_tools::reopen(project, lead, card, None, "again").unwrap();
        assert!(!cancelled.wanted(project, card));
        // A merged card is wanted only while it is merged and not reopened.
        let merged = tidy(TidyWhy::Merged);
        assert!(!merged.wanted(project, card));
        project.cards[0].merged = true;
        assert!(merged.wanted(project, card));
        // Another live card in the same folder keeps it.
        let mut other = project.cards[0].clone();
        (other.id, other.merged) = (card + 100, false);
        project.cards.push(other);
        assert!(!merged.wanted(project, card));
        // The user's Cancel: only once the card is gone.
        let user = tidy(TidyWhy::UserCancel);
        assert!(!user.wanted(project, card));
        project.cards.retain(|c| c.id != card && c.id != card + 100);
        assert!(user.wanted(project, card));
    }

    #[test]
    fn a_reopen_waits_while_the_folder_is_being_checked_for_removal() {
        let mut app = queue_app(0);
        app.state.projects[0].queue[0].task = "do it".to_owned();
        let _ = app.start_queued(0);
        let project = &mut app.state.projects[0];
        let (card, worker) = (project.cards[0].id, project.cards[0].worker);
        let lead = project.lead_of(0).unwrap().id;
        project.agent_mut(worker).unwrap().busy = false;
        card_tools::finish(
            project,
            lead,
            card,
            card_tools::Outcome::Cancelled,
            None,
            "x",
        )
        .unwrap();
        let folder = project.cards[0].worktree.clone();
        let reopen = format!(
            "```sugento\n[{{\"do\":\"reopen_card\",\"card\":{card},\"reason\":\"again\"}}]\n```"
        );
        app.tidying.insert(folder.clone());
        let _ = app.apply_actions(0, lead, actions::parse(&reopen).0);
        assert!(
            app.state.projects[0].cards[0].marks.ended.is_some(),
            "refused while the folder is being removed"
        );
        app.tidying.remove(&folder);
        let _ = app.apply_actions(0, lead, actions::parse(&reopen).0);
        assert!(app.state.projects[0].cards[0].marks.ended.is_none());
    }

    #[test]
    fn a_seed_copy_still_running_keeps_the_folder() {
        let root = std::env::temp_dir().join(format!("sugento-tidy-seed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tree = root.join(".sugento-worktrees").join("wt");
        std::fs::create_dir_all(&tree).unwrap();
        let tidy = Tidy {
            repo: root.join("repo"),
            worktree: tree.clone(),
            branch: "b".into(),
            title: "t".into(),
            why: TidyWhy::Cancelled,
            pr: None,
            seed_running: true,
            seed_off: true,
            seed_list: vec![],
        };
        assert_eq!(
            tidy_now(&tidy),
            Some("kept: seed copy still running".to_owned())
        );
        assert!(tree.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn no_turn_starts_and_no_retry_runs_in_a_folder_being_removed() {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        app.state.current = Some(0);
        let id = app.state.projects[0].cards[0].worker;
        app.state.projects[0].agent_mut(id).unwrap().ready = true;
        let cwd = app.state.projects[0].agent(id).unwrap().cwd.clone();
        app.tidying.insert(cwd.clone());
        // A message waits in the inbox; no turn starts.
        app.state.projects[0].deliver(id, "lead:web", "hello");
        let _ = app.after_change(0);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(!agent.busy && !agent.inbox.is_empty());
        // Retry on a closed (archived) worker does not reopen it.
        app.state.projects[0].cards[0].closed = true;
        app.state.projects[0].cards[0].merged = true;
        let _ = app.update(Message::Retry(id));
        let card = &app.state.projects[0].cards[0];
        assert!(card.closed && card.merged, "refused while tidying");
        assert!(app.notice.is_some());
        // Retry on a plain worker starts nothing either.
        app.state.projects[0].cards[0].closed = false;
        app.state.projects[0].cards[0].merged = false;
        let _ = app.update(Message::Retry(id));
        assert!(!app.state.projects[0].agent(id).unwrap().busy);
    }

    /// An app whose first card is ended and whose repo is `repo`, in a temp folder.
    fn ended_app() -> (App, AgentId, PathBuf) {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        app.state.current = Some(0);
        let id = app.state.projects[0].cards[0].worker;
        let cwd = app.state.projects[0].agent(id).unwrap().cwd.clone();
        app.state.projects[0].cards[0].merged = true;
        (app, id, cwd)
    }

    #[test]
    fn a_folder_held_by_two_jobs_stays_marked_until_both_end() {
        let mut marks = InUse::default();
        let f = PathBuf::from("w1");
        marks.insert(f.clone());
        marks.insert(f.clone());
        marks.remove(&f);
        assert!(marks.contains(&f), "the other job still deletes");
        marks.remove(&f);
        assert!(!marks.contains(&f));
        marks.remove(&f);
        assert!(!marks.contains(&f));
    }

    #[test]
    fn free_now_skips_a_worker_with_a_turn_running() {
        let (mut app, id, cwd) = ended_app();
        assert!(app.ended_build_folders(0).iter().any(|e| e.job.1 == cwd));
        app.state.projects[0].agent_mut(id).unwrap().busy = true;
        assert!(app.ended_build_folders(0).is_empty());
        app.state.projects[0].agent_mut(id).unwrap().busy = false;
        app.state.projects[0].agent_mut(id).unwrap().in_flight = true;
        assert!(app.ended_build_folders(0).is_empty());
    }

    #[test]
    fn free_now_marks_folders_so_no_turn_or_reopen_starts_and_runs_once() {
        let (mut app, id, cwd) = ended_app();
        app.state.projects[0].agent_mut(id).unwrap().ready = true;
        app.settings = None;
        let _ = app.free_build_now();
        assert!(app.freeing);
        assert!(app.tidying.contains(&cwd), "folder is marked in use");
        // A turn does not start while it runs.
        app.state.projects[0].deliver(id, "lead:web", "hello");
        let _ = app.after_change(0);
        assert!(!app.state.projects[0].agent(id).unwrap().busy);
        // A second press is ignored.
        let _ = app.update(Message::FreeBuild);
        assert!(app.tidying.contains(&cwd));
        // The end releases the folder.
        let _ = app.update(Message::BuildFreed(0, None, vec![cwd.clone()]));
        assert!(!app.freeing && !app.tidying.contains(&cwd));
    }

    #[test]
    fn a_message_that_waited_does_not_start_a_turn_in_a_removed_folder() {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        app.state.current = Some(0);
        let (card, id) = {
            let c = &app.state.projects[0].cards[0];
            (c.id, c.worker)
        };
        app.state.projects[0].agent_mut(id).unwrap().ready = true;
        let cwd = app.state.projects[0].agent(id).unwrap().cwd.clone();
        app.tidying.insert(cwd.clone());
        app.state.projects[0].deliver(id, "lead:web", "hello");
        let _ = app.after_change(0);
        assert!(!app.state.projects[0].agent(id).unwrap().busy);
        // The folder was removed: the waiting message must not run there.
        let _ = app.update(Message::FolderTidied(
            0,
            card,
            "t".into(),
            cwd.clone(),
            None,
        ));
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(!agent.busy && !agent.inbox.is_empty());
        assert!(!agent.ready, "the folder has to be made again first");
        assert!(!agent.error.is_empty(), "and the user is told");
        assert!(!app.tidying.contains(&cwd));
    }

    #[test]
    fn a_new_task_cannot_get_around_the_breaker() {
        let mut app = queue_app(0);
        app.state.projects[0].queue[0].task = "do it".to_owned();
        let _ = app.start_queued(0);
        for _ in 0..3 {
            fail_newest(&mut app);
        }
        let card = app.state.projects[0].cards[0].id;
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        let again = "```sugento\n[{\"do\":\"spawn\",\"title\":\"a\",\"task\":\"b\",\"issue\":7},{\"do\":\"queue\",\"title\":\"a\",\"task\":\"b\",\"issue\":7}]\n```";
        let _ = app.apply_actions(0, lead, actions::parse(again).0);
        let _ = app.start_queued(0);
        assert_eq!(app.state.projects[0].cards.len(), 1);
        assert_eq!(app.state.projects[0].queue[0].failed, 3);

        // The user removing the card reopens it, but starts nothing.
        queue::reopen(&mut app.state.projects[0], card);
        app.remove_card(0, card);
        let _ = app.start_queued(0);
        assert!(app.state.projects[0].cards.is_empty());
        assert!(queue::broken_note(&app.state.projects[0], 0, 7).is_none());
    }

    #[test]
    fn a_silent_exit_counts_but_a_stopped_worker_does_not() {
        let mut app = queue_app(0);
        app.state.projects[0].queue[0].task = "do it".to_owned();
        let _ = app.start_queued(0);
        let project = &mut app.state.projects[0];
        let card = project.cards[0].id;
        let worker = project.cards[0].worker;
        project.cards[0].kind = model::Kind::NeedsYou;
        project.cards[0].updated = 0;
        let agent = project.agent_mut(worker).unwrap();
        agent.ready = true;
        agent.inbox.clear();
        agent.silent = true;
        assert_eq!(queue::silent_exits(project, 0, 100), [card]);
        resume::user_stopped(project.agent_mut(worker).unwrap());
        assert!(queue::silent_exits(project, 0, 100).is_empty());
        assert_eq!(queue::attempt_failed(project, card, "silent"), None);
        assert_eq!(project.queue[0].failed, 0);
        resume::user_wrote(project.agent_mut(worker).unwrap());
        assert_eq!(
            queue::attempt_failed(project, card, "silent"),
            Some(queue::Failure::Retry { tries: 1 })
        );
        // The old attempt can no longer finish the task.
        assert!(queue::stale(project, card));
    }

    #[test]
    fn a_task_on_a_base_behind_main_waits_and_uses_no_attempt() {
        let mut app = queue_app(0);
        app.check_bases = true;
        app.state.projects[0].queue[0].task = "do it".to_owned();
        // The base is checked first; nothing starts meanwhile, and only once.
        let _ = app.start_queued(0);
        let _ = app.start_queued(0);
        assert!(app.state.projects[0].cards.is_empty());
        assert_eq!(app.base_checks.len(), 1);
        let why = "its base `main` is 2 commits behind origin/main and has 1 commit of its own";
        let _ = app.on_base_checked(0, 0, vec![base::Base::Behind(why.to_owned())]);
        let project = &app.state.projects[0];
        assert!(project.cards.is_empty());
        let item = &project.queue[0];
        assert_eq!((item.failed, item.held.as_str()), (0, why));
        assert!(queue::broken_note(project, 0, 7).is_none());
        // The queue says why, the lead hears it once, and no new check runs
        // until the wait is over.
        assert_eq!(queue::blocked(project, item).as_deref(), Some(why));
        let heard = |app: &App| {
            let lead = app.state.projects[0].lead_of(0).unwrap();
            let mail = lead.transcript.iter().filter(|e| e.who == Who::System);
            mail.filter(|e| e.text.contains("was not started")).count()
        };
        assert_eq!(heard(&app), 1);
        assert!(app.base_checks.is_empty());
        // Later the base is up to date: it starts, from main's newer commit.
        app.state.projects[0].queue[0].held_at = 0;
        let _ = app.start_queued(0);
        assert_eq!(app.base_checks.len(), 1);
        let _ = app.on_base_checked(0, 0, vec![base::Base::Ready(Some("abc".to_owned()))]);
        let project = &app.state.projects[0];
        assert_eq!(project.cards.len(), 1);
        let item = &project.queue[0];
        assert_eq!(item.card, Some(project.cards[0].id));
        assert_eq!((item.failed, item.held.as_str()), (0, ""));
        assert_eq!(heard(&app), 1);
    }

    #[test]
    fn ready_tasks_share_one_check_and_a_replaced_branch_is_checked_again() {
        let mut app = queue_app(0);
        app.check_bases = true;
        let project = &mut app.state.projects[0];
        project.max_running = 4;
        project.repos[0].max_workers = 4;
        project.queue[0].task = "first".into();
        project.queue.push(queue::Item {
            issue: 8,
            title: "second".into(),
            task: "second".into(),
            ..Default::default()
        });
        let _ = app.start_queued(0);
        assert_eq!(app.base_checks[&(0, 0)].1.len(), 2);
        app.state.projects[0].queue[0].branch = Some("replacement".into());
        let _ = app.on_base_checked(0, 0, vec![base::Base::Ready(None); 2]);
        let project = &app.state.projects[0];
        assert_eq!(project.cards.len(), 1);
        assert_eq!(project.cards[0].issue, Some(8));
        assert_eq!(app.base_checks[&(0, 0)].1[0].branch, "replacement");
    }

    #[test]
    fn a_task_cancelled_while_its_base_is_checked_never_starts() {
        let mut app = queue_app(0);
        app.check_bases = true;
        app.state.projects[0].queue[0].task = "do it".to_owned();
        let _ = app.start_queued(0);
        app.state.projects[0].queue[0].cancelled = true;
        let _ = app.on_base_checked(0, 0, vec![base::Base::Ready(None)]);
        let project = &app.state.projects[0];
        assert!(project.cards.is_empty());
        assert!(project.queue[0].held.is_empty());
        assert!(app.base_checks.is_empty());
    }

    #[test]
    fn spawn_is_refused_for_a_queued_or_held_issue_and_names_the_holder() {
        let mut app = queue_app(0);
        // Waiting in the queue: the lead is named.
        let why = queue::spawn_refusal(&app.state.projects[0], 0, 7).unwrap();
        assert!(why.contains("already queued by"), "{why}");
        assert!(queue::spawn_refusal(&app.state.projects[0], 0, 8).is_none());
        // Held by a worker: the worker is named.
        let _ = app.start_queued(0);
        let project = &app.state.projects[0];
        let worker = project.agent(project.cards[0].worker).unwrap().name.clone();
        let why = queue::spawn_refusal(project, 0, 7).unwrap();
        assert!(why.contains(&worker), "{why}");
        // A cancelled task frees the issue again.
        let project = &mut app.state.projects[0];
        project.cards[0].marks.ended = Some(card_tools::Ended {
            outcome: card_tools::Outcome::Cancelled,
            summary: "x".to_owned(),
            column: 0,
            cancelled_issue: false,
        });
        assert!(queue::spawn_refusal(project, 0, 7).is_none());
    }

    #[test]
    fn spawn_refusal_covers_an_idle_holder_but_not_another_repo_or_a_merged_card() {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        let project = &mut app.state.projects[0];
        let worker = project.cards[0].worker;
        // Idle: not busy, nothing to do, still holds the issue.
        project.agent_mut(worker).unwrap().busy = false;
        assert!(queue::spawn_refusal(project, 0, 7).is_some());
        // The same number in another repo is a different issue.
        assert!(queue::spawn_refusal(project, 1, 7).is_none());
        // A merged card no longer holds it.
        project.cards[0].merged = true;
        assert!(queue::spawn_refusal(project, 0, 7).is_none());
    }

    #[test]
    fn cancelling_halts_the_running_turn_of_the_worker() {
        let (mut app, card, worker) = merged_app();
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        app.state.projects[0].deliver(worker, "user", "go");
        let _ = app.pump(0, None);
        assert!(app.turns.contains_key(&(0, worker)));
        let finish = Action::FinishCard {
            card,
            outcome: card_tools::Outcome::Cancelled,
            column: None,
            summary: "not needed".to_owned(),
        };
        let _ = app.apply_actions(0, lead, vec![finish]);
        assert!(!app.turns.contains_key(&(0, worker)));
        assert!(!app.state.projects[0].agent(worker).unwrap().busy);
    }

    #[test]
    fn a_failed_setup_frees_the_issue_for_a_new_worker() {
        let mut app = queue_app(0);
        // Not a queued task text, so it is not tried again by itself.
        let _ = app.start_queued(0);
        let card = app.state.projects[0].cards[0].id;
        assert!(queue::live_card(&app.state.projects[0], 0, 7).is_some());
        let _ = app.on_worktree(0, card, Err("no".to_owned()));
        let project = &app.state.projects[0];
        assert!(queue::live_card(project, 0, 7).is_none());
        // It is not retried by itself.
        assert_eq!(project.cards.len(), 1);

        let lead = project.lead_of(0).unwrap().id;
        let _ = app.start_worker(
            0,
            lead,
            0,
            "again".to_owned(),
            String::new(),
            None,
            None,
            Some(7),
            None,
        );
        let new = app.state.projects[0].cards[1].id;
        assert_eq!(app.state.projects[0].queue[0].card, Some(new));
        // Cancelling the leftover card leaves the issue alone.
        queue::cancel(&mut app.state.projects[0], card);
        assert!(!app.state.projects[0].queue[0].cancelled);
        queue::cancel(&mut app.state.projects[0], new);
        assert!(app.state.projects[0].queue[0].cancelled);
    }

    #[test]
    fn only_workers_count_and_wait_for_a_slot() {
        let chief = Role::Chief;
        let lead = Role::Lead { repo: 0 };
        let worker = Role::Worker { repo: 0, card: 1 };
        let full = [(&worker, true), (&worker, true)];
        assert!(may_start(&chief, full.into_iter(), 2));
        assert!(may_start(&lead, full.into_iter(), 2));
        assert!(!may_start(&worker, full.into_iter(), 2));
        // A limit of 0 means no worker may start. It does not mean "no limit".
        assert!(!may_start(&worker, [].into_iter(), 0));
        assert!(may_start(&chief, [].into_iter(), 0));
        assert!(may_start(&lead, [].into_iter(), 0));
        // A limit of 1: one worker at a time.
        assert!(may_start(&worker, [].into_iter(), 1));
        assert!(!may_start(&worker, [(&worker, true)].into_iter(), 1));
        // Busy chief and leads leave the worker slots free.
        let busy = [
            (&chief, true),
            (&lead, true),
            (&worker, true),
            (&worker, false),
        ];
        assert!(may_start(&worker, busy.into_iter(), 2));
    }

    #[test]
    fn the_prompt_says_when_the_user_interrupted() {
        let notes = ["note".to_owned()];
        let mail = [
            "[from user] one".to_owned(),
            "[from lead:web] two".to_owned(),
        ];
        assert_eq!(
            turn_prompt(String::new(), true, &notes, &mail),
            "The user interrupted your earlier turn with a new message.\n\n\
             note\n\n[from user] one\n\n[from lead:web] two"
        );
        assert_eq!(
            turn_prompt("role\n\n".to_owned(), false, &[], &mail[..1]),
            "role\n\n[from user] one"
        );
    }

    /// A busy chief with a turn running and two held messages.
    fn busy_with_held() -> (App, AgentId) {
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let id = app.state.projects[0].chief().unwrap().id;
        app.selected = Some(id);
        let chief = app.state.projects[0].agent_mut(id).unwrap();
        chief.inbox.clear();
        let _ = app.answer(id, "go");
        assert!(app.turns.contains_key(&(0, id)));
        app.state.projects[0].agent_mut(id).unwrap().inbox.clear();
        for words in ["first", "second"] {
            app.input = words.to_owned();
            let _ = app.hold();
        }
        assert_eq!(app.state.projects[0].agent(id).unwrap().held.len(), 2);
        (app, id)
    }

    fn end_turn(app: &mut App, id: AgentId, error: Option<&str>) {
        if let Some(turn) = app.turns.get(&(0, id)) {
            let number = turn.number;
            let error = error.map(str::to_owned);
            let _ = app.on_run(0, id, number, RunEvent::Finished { error });
        }
    }

    fn said_in_chat(app: &App, id: AgentId, text: &str) -> bool {
        let agent = app.state.projects[0].agent(id).unwrap();
        agent
            .transcript
            .iter()
            .any(|e| e.who == Who::User && e.text == text)
    }

    #[test]
    fn held_messages_go_out_in_order_after_a_clean_turn() {
        let (mut app, id) = busy_with_held();
        end_turn(&mut app, id, None);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.held.is_empty());
        // Each went through the normal path: in the chat, in order, and the
        // next turn started with them.
        let said: Vec<&str> = agent
            .transcript
            .iter()
            .filter(|e| e.who == Who::User && (e.text == "first" || e.text == "second"))
            .map(|e| e.text.as_str())
            .collect();
        assert_eq!(said, ["first", "second"]);
        assert!(agent.busy && app.turns.contains_key(&(0, id)));
    }

    #[test]
    fn a_clean_turn_end_answers_an_open_question_like_a_typed_message() {
        let (mut app, id) = busy_with_held();
        app.state.projects[0].agent_mut(id).unwrap().needs_user = true;
        end_turn(&mut app, id, None);
        assert!(!app.state.projects[0].agent(id).unwrap().needs_user);
    }

    #[test]
    fn a_turn_end_after_a_user_stop_sends_nothing() {
        let (mut app, id) = busy_with_held();
        // The stop mark is set while the turn's entry is still there, so the
        // turn end gets all the way to the stop check.
        resume::user_stopped(app.state.projects[0].agent_mut(id).unwrap());
        let number = app.turns[&(0, id)].number;
        let _ = app.on_run(0, id, number, RunEvent::Finished { error: None });
        let agent = app.state.projects[0].agent(id).unwrap();
        assert_eq!(agent.held.len(), 2);
        assert!(!said_in_chat(&app, id, "first") && agent.stopped_by_user);
        // The real Stop drops the turn, so its late end is ignored too.
        let (mut app, id) = busy_with_held();
        let number = app.turns[&(0, id)].number;
        app.stop_by_user(0, id);
        let _ = app.on_run(0, id, number, RunEvent::Finished { error: None });
        let agent = app.state.projects[0].agent(id).unwrap();
        assert_eq!(agent.held.len(), 2);
        assert!(agent.inbox.is_empty() && !app.turns.contains_key(&(0, id)));
        // Typing after the stop lifts the pause, so a later good turn sends.
        let _ = app.answer(id, "carry on");
        assert!(!app.state.projects[0].agent(id).unwrap().hold_paused);
    }

    #[test]
    fn a_clean_turn_end_of_a_finished_worker_drops_its_held_messages() {
        let (mut app, _) = busy_with_held();
        let project = &mut app.state.projects[0];
        let (worker, card) = project
            .agents
            .iter()
            .find_map(|a| match a.role {
                Role::Worker { card, .. } => Some((a.id, card)),
                _ => None,
            })
            .unwrap();
        project.agent_mut(worker).unwrap().inbox.clear();
        app.selected = Some(worker);
        let _ = app.answer(worker, "go");
        assert!(app.turns.contains_key(&(0, worker)));
        let project = &mut app.state.projects[0];
        project.agent_mut(worker).unwrap().hold(
            "late".to_owned(),
            model::Thread::General,
            Vec::new(),
        );
        project
            .cards
            .iter_mut()
            .find(|c| c.id == card)
            .unwrap()
            .merged = true;
        end_turn(&mut app, worker, None);
        assert!(!said_in_chat(&app, worker, "late"));
        assert!(app.state.projects[0].agent(worker).unwrap().held.is_empty());
    }

    /// #525: a failing save is said once, kept quiet while it goes on, and
    /// taken back when a write works again.
    #[test]
    fn a_failing_save_is_said_once_and_cleared_when_it_works() {
        let mut app = test_app();
        app.note_save_trouble(true);
        assert_eq!(app.notice.as_deref(), Some(words::SAVE_FAILED));
        assert!(app.save_failed.get());
        // Closed by the user while it still fails: not said again each tick.
        app.notice = None;
        app.note_save_trouble(true);
        assert_eq!(app.notice, None);
        app.notice = Some(words::SAVE_FAILED.to_owned());
        app.note_save_trouble(false);
        assert_eq!(app.notice, None);
        assert!(!app.save_failed.get());
        // Another notice is left alone.
        app.notice = Some("other".to_owned());
        app.note_save_trouble(false);
        assert_eq!(app.notice.as_deref(), Some("other"));
    }

    /// #525: Quit leaves the newest data on the disk.
    #[test]
    fn the_last_save_is_on_the_disk_after_quit() {
        let mut app = test_app();
        app.demo = false;
        app.state.scale = 1.75;
        let _ = app.update(Message::Quit);
        assert!(store::finish());
        let path = store::folder().unwrap().join("state.json");
        let raw: model::State = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(raw.scale, 1.75);
    }

    /// Review of #525: demo mode never hands anything to the writer, also on
    /// Quit.
    #[test]
    fn demo_mode_never_writes_the_state() {
        let mut app = test_app();
        app.demo = true;
        app.state.scale = 2.5;
        app.save();
        let _ = app.update(Message::Quit);
        assert!(store::finish());
        let path = store::folder().unwrap().join("state.json");
        if let Ok(raw) = std::fs::read(path) {
            let saved: model::State = serde_json::from_slice(&raw).unwrap();
            assert_ne!(saved.scale, 2.5);
        }
    }

    #[test]
    fn edit_saves_the_state() {
        let (mut app, id) = busy_with_held();
        app.demo = false;
        let first = app.state.projects[0].agent(id).unwrap().held[0].id;
        let _ = app.held(id, first, HeldAct::Edit);
        assert_eq!(app.input, "first");
        let saved = store::load();
        let agent = saved.projects[0].agent(id).unwrap();
        assert_eq!(agent.held.len(), 1);
        assert_eq!(agent.held[0].text, "second");
    }

    #[test]
    fn a_failed_turn_keeps_them_until_resume_even_after_a_clean_retry() {
        let (mut app, id) = busy_with_held();
        end_turn(&mut app, id, Some("boom"));
        assert_eq!(app.state.projects[0].agent(id).unwrap().held.len(), 2);
        assert!(!said_in_chat(&app, id, "first"));
        // A retry that ends well does not send them either.
        let _ = app.answer(id, "retry");
        assert!(app.turns.contains_key(&(0, id)), "the retry started a turn");
        end_turn(&mut app, id, None);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert_eq!(agent.held.len(), 2);
        // Resume sends all, in order.
        let _ = app.held(id, 1, HeldAct::Resume);
        assert!(said_in_chat(&app, id, "first") && said_in_chat(&app, id, "second"));
        assert!(app.state.projects[0].agent(id).unwrap().held.is_empty());
    }

    #[test]
    fn holding_on_an_idle_agent_sends_at_once() {
        let (mut app, id) = busy_with_held();
        end_turn(&mut app, id, None);
        app.state.projects[0].agent_mut(id).unwrap().busy = false;
        app.input = "now".to_owned();
        let _ = app.hold();
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.held.is_empty());
        assert!(agent.transcript.iter().any(|e| e.text == "now"));
    }

    /// Holds "look" with one image in the box, while the agent is busy.
    fn hold_with_image(app: &mut App) {
        app.images.push(paste::sample());
        app.input = "look".to_owned();
        let _ = app.hold();
    }

    #[test]
    fn hold_moves_the_image_onto_the_card() {
        let (mut app, id) = busy_with_held();
        hold_with_image(&mut app);
        assert!(app.images.is_empty() && app.input.is_empty());
        let card = app.state.projects[0]
            .agent(id)
            .unwrap()
            .held
            .last()
            .unwrap();
        assert_eq!(card.text, "look");
        assert_eq!(card.images.len(), 1);
        assert!(card.images[0].is_file(), "the image is saved as a file");
    }

    #[test]
    fn a_held_image_is_sent_after_a_clean_turn() {
        let (mut app, id) = busy_with_held();
        hold_with_image(&mut app);
        let path = app.state.projects[0].agent(id).unwrap().held[2].images[0].clone();
        end_turn(&mut app, id, None);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.held.is_empty());
        let expected = paste::with_images("look", std::slice::from_ref(&path));
        assert!(
            agent
                .transcript
                .iter()
                .any(|e| e.who == Who::User && e.text == expected),
            "the sent message carries the image line"
        );
    }

    #[test]
    fn edit_puts_the_held_image_back_in_the_box() {
        let (mut app, id) = busy_with_held();
        app.demo = false;
        hold_with_image(&mut app);
        let card = app.state.projects[0].agent(id).unwrap().held[2].id;
        let _ = app.held(id, card, HeldAct::Edit);
        assert_eq!(app.input, "look");
        assert_eq!(app.images.len(), 1);
        assert!(app.state.projects[0].agent(id).unwrap().held.len() == 2);
    }

    #[test]
    fn a_held_image_stays_held_after_a_user_stop() {
        let (mut app, id) = busy_with_held();
        hold_with_image(&mut app);
        app.stop_by_user(0, id);
        end_turn(&mut app, id, None);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert_eq!(agent.held.len(), 3, "nothing held went out after Stop");
        assert!(
            !agent
                .transcript
                .iter()
                .any(|e| e.text.contains("Attached image"))
        );
    }

    #[test]
    fn a_missing_held_image_is_left_out_with_a_note() {
        let (mut app, id) = busy_with_held();
        hold_with_image(&mut app);
        let path = app.state.projects[0].agent(id).unwrap().held[2].images[0].clone();
        std::fs::remove_file(&path).unwrap();
        end_turn(&mut app, id, None);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.held.is_empty());
        assert!(
            agent
                .transcript
                .iter()
                .any(|e| e.who == Who::User && e.text == "look"),
            "the text goes out with no image line"
        );
        assert_eq!(
            app.notice.as_deref(),
            Some("1 image was no longer on this computer")
        );
    }

    #[test]
    fn two_held_cards_keep_their_own_images() {
        let (mut app, id) = busy_with_held();
        hold_with_image(&mut app);
        hold_with_image(&mut app);
        let agent = app.state.projects[0].agent(id).unwrap();
        let (one, two) = (
            agent.held[2].images[0].clone(),
            agent.held[3].images[0].clone(),
        );
        assert_ne!(one, two);
        // The turn fails, so Resume sends all four in order.
        end_turn(&mut app, id, Some("boom"));
        let _ = app.held(id, 1, HeldAct::Resume);
        let agent = app.state.projects[0].agent(id).unwrap();
        let line = |path: &std::path::PathBuf| {
            agent
                .transcript
                .iter()
                .filter(|e| e.who == Who::User && e.text.contains(&path.display().to_string()))
                .count()
        };
        assert_eq!((line(&one), line(&two)), (1, 1));
    }

    #[test]
    fn delete_removes_the_held_image_file() {
        let (mut app, id) = busy_with_held();
        app.demo = false;
        hold_with_image(&mut app);
        let card = app.state.projects[0].agent(id).unwrap().held[2].clone();
        let path = card.images[0].clone();
        assert!(path.is_file());
        let _ = app.held(id, card.id, HeldAct::Delete);
        assert!(!path.exists(), "the deleted card's image file is removed");
    }

    #[test]
    fn edit_reuses_the_saved_image_file() {
        let (mut app, id) = busy_with_held();
        app.demo = false;
        hold_with_image(&mut app);
        let card = app.state.projects[0].agent(id).unwrap().held[2].clone();
        let _ = app.held(id, card.id, HeldAct::Edit);
        assert_eq!(
            app.images[0].saved.as_deref(),
            Some(card.images[0].as_path())
        );
        assert_eq!((app.images[0].width, app.images[0].height), (640, 480));
        let saved = app.save_images().unwrap();
        assert_eq!(saved, card.images, "no second copy is made");
    }

    #[test]
    fn removing_an_edited_image_deletes_its_file() {
        let (mut app, id) = busy_with_held();
        app.demo = false;
        hold_with_image(&mut app);
        let card = app.state.projects[0].agent(id).unwrap().held[2].clone();
        let _ = app.held(id, card.id, HeldAct::Edit);
        let path = card.images[0].clone();
        assert!(path.is_file());
        let _ = app.update(Message::RemoveImage(0));
        assert!(app.images.is_empty());
        assert!(!path.exists(), "the file of an image taken out is removed");
    }

    #[test]
    fn pasting_starts_a_task_and_leaves_the_window_free() {
        let mut app = test_app();
        // The task is only built here, not run: nothing is read or saved yet.
        let task = app.update(Message::PasteKey);
        assert_eq!(task.units(), 1, "the work is a task, not done inline");
        assert!(app.images.is_empty());
        assert_eq!(app.adding_images, 1, "the box says it is adding an image");
        // When the work is done the image is in the box and the note is gone.
        let _ = app.update(Message::ImagePasted(
            app.draft_key(),
            Ok(Some(paste::sample())),
        ));
        assert_eq!((app.images.len(), app.adding_images), (1, 0));
    }

    #[test]
    fn sending_waits_for_an_image_still_being_added() {
        let mut app = test_app();
        app.input = "look at this".to_owned();
        let _ = app.update(Message::PasteKey);
        let _ = app.send();
        assert_eq!(app.notice.as_deref(), Some(words::WAIT_FOR_IMAGE));
        assert_eq!(
            app.input, "look at this",
            "nothing went out without the image"
        );
        let _ = app.update(Message::ImagePasted(
            app.draft_key(),
            Ok(Some(paste::sample())),
        ));
        assert_eq!((app.images.len(), app.adding_images), (1, 0));
    }

    #[test]
    fn a_paste_that_fails_says_why_in_plain_words() {
        let mut app = test_app();
        let _ = app.update(Message::PasteKey);
        let _ = app.update(Message::ImagePasted(
            app.draft_key(),
            Err(words::CLIPBOARD_BUSY.to_owned()),
        ));
        assert_eq!(app.notice.as_deref(), Some(words::CLIPBOARD_BUSY));
        assert_eq!((app.images.len(), app.adding_images), (0, 0));
    }

    #[test]
    fn an_old_held_card_without_images_loads() {
        let card: model::Held = serde_json::from_str(r#"{"id":1,"text":"hi"}"#).unwrap();
        assert_eq!(card.text, "hi");
        assert!(card.images.is_empty());
    }

    #[test]
    fn held_messages_survive_a_save_and_old_files_load() {
        let (app, id) = busy_with_held();
        let agent = app.state.projects[0].agent(id).unwrap();
        let json = serde_json::to_value(agent).unwrap();
        let back: model::Agent = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back.held, agent.held);
        let mut old = json;
        old.as_object_mut().unwrap().remove("held");
        old.as_object_mut().unwrap().remove("hold_paused");
        let back: model::Agent = serde_json::from_value(old).unwrap();
        assert!(back.held.is_empty() && !back.hold_paused);
    }

    #[test]
    fn a_held_message_keeps_its_thread_and_dies_with_its_task() {
        let (mut app, id) = busy_with_held();
        app.state.projects[0].agent_mut(id).unwrap().held[0].thread = model::Thread::Card(5);
        end_turn(&mut app, id, None);
        let agent = app.state.projects[0].agent(id).unwrap();
        let said = agent.transcript.iter().find(|e| e.text == "first").unwrap();
        assert_eq!(said.thread, model::Thread::Card(5));

        // A worker whose card merged drops its held messages, with a notice.
        let project = &mut app.state.projects[0];
        let (worker, card) = project
            .agents
            .iter()
            .find_map(|a| match a.role {
                Role::Worker { card, .. } => Some((a.id, card)),
                _ => None,
            })
            .unwrap();
        project
            .agent_mut(worker)
            .unwrap()
            .hold("x".to_owned(), model::Thread::General, Vec::new());
        project
            .cards
            .iter_mut()
            .find(|c| c.id == card)
            .unwrap()
            .merged = true;
        let _ = app.after_change(0);
        assert!(app.state.projects[0].agent(worker).unwrap().held.is_empty());
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.contains("Dropped 1"))
        );
    }

    #[test]
    fn changed_instructions_are_sent_again_until_a_turn_has_them() {
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let id = app.state.projects[0].chief().unwrap().id;
        let chief = app.state.projects[0].agent_mut(id).unwrap();
        chief.busy = false;
        chief.inbox.clear();
        // As loaded from data saved before the version was kept.
        let mut saved = serde_json::to_value(&*chief).unwrap();
        saved.as_object_mut().unwrap().remove("instructions");
        saved["primed"] = true.into();
        *chief = serde_json::from_value(saved).unwrap();
        let sent = |app: &App| {
            let project = &app.state.projects[0];
            instructions_for(project, project.agent(id).unwrap(), false)
        };
        let end = |app: &mut App, started: bool| {
            let number = app.turns[&(0, id)].number;
            if started {
                let _ = app.on_run(0, id, number, RunEvent::Session("s".to_owned()));
            }
            let error = (!started).then(|| "no such tool".to_owned());
            let _ = app.on_run(0, id, number, RunEvent::Finished { error });
        };

        let (text, version) = sent(&app);
        assert!(text.starts_with(&format!("{UPDATED}\nYou are one agent")));
        // A turn that never started changes nothing.
        let _ = app.answer(id, "go");
        end(&mut app, false);
        assert_eq!(sent(&app), (text, version.clone()));

        let _ = app.answer(id, "again");
        assert_eq!(app.turns[&(0, id)].instructions, version);
        end(&mut app, true);
        assert_eq!(sent(&app), (String::new(), None));
        let _ = app.answer(id, "more");
        assert_eq!(app.turns[&(0, id)].instructions, None);
        end(&mut app, true);

        app.state.projects[0].name.push('!');
        let (text, changed) = sent(&app);
        assert!(text.starts_with(UPDATED));
        assert_ne!(changed, version);
    }

    #[test]
    fn a_new_agent_gets_its_instructions_once() {
        let mut project = demo::state().projects.remove(0);
        let mut agent = project.chief().unwrap().clone();
        agent.primed = false;
        let (text, version) = instructions_for(&project, &agent, false);
        assert_eq!(text, prompts::preamble(&project, &agent));
        agent.primed = true;
        agent.instructions = version.unwrap();
        assert_eq!(
            instructions_for(&project, &agent, false),
            (String::new(), None)
        );

        // Another worker coming or going is not an update.
        let worker = |a: &&Agent| matches!(a.role, Role::Worker { .. });
        let mut one = project.agents.iter().find(worker).unwrap().clone();
        one.name = "worker:999".to_owned();
        one.role = Role::Worker { repo: 0, card: 999 };
        let first = project.agents.iter().find(worker).unwrap().clone();
        let with = prompts::version(&project, &first);
        project.agents.push(one);
        assert_eq!(prompts::version(&project, &first), with);
        assert!(prompts::preamble(&project, &first).contains("`worker:999`"));
    }

    /// The tasks are dropped here, so no real tool is started.
    #[test]
    fn a_user_message_restarts_a_busy_agent_and_old_events_are_ignored() {
        let mut app = test_app();
        // Demo mode: nothing is saved.
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let id = app.state.projects[0].chief().unwrap().id;
        app.state.projects[0].agent_mut(id).unwrap().busy = false;
        app.state.projects[0].agent_mut(id).unwrap().inbox.clear();

        let _ = app.answer(id, "first");
        let old = app.turns[&(0, id)].number;
        let _ = app.answer(id, "second");
        let new = app.turns[&(0, id)].number;
        assert_ne!(old, new);
        // The first turn never reached the tool, so its message is sent again.
        let (_, mail) = app.state.projects[0]
            .agent(id)
            .unwrap()
            .unsent
            .clone()
            .unwrap();
        assert_eq!(mail, ["[from user] first", "[from user] second"]);

        let _ = app.on_run(0, id, old, RunEvent::Finished { error: None });
        assert!(app.state.projects[0].agent(id).unwrap().busy);
        assert_eq!(app.turns[&(0, id)].number, new);

        // Mail from another agent waits for the turn to end.
        app.state.projects[0].deliver(id, "lead:web", "later");
        let _ = app.after_change(0);
        assert_eq!(app.turns[&(0, id)].number, new);

        let _ = app.on_run(0, id, new, RunEvent::Session("s".to_owned()));
        assert!(app.state.projects[0].agent(id).unwrap().unsent.is_none());
    }

    /// An app whose project lives in a temp folder, and its orchestrator.
    fn repo_app(label: &str, mode: model::Mode) -> (App, PathBuf, AgentId) {
        let mut app = test_app();
        let (root, mut project) = add_repo::tests::project_in(label);
        project.cards.clear();
        project.queue.clear();
        project
            .agents
            .retain(|a| matches!(a.role, Role::Chief | Role::Lead { .. }));
        for agent in &mut project.agents {
            agent.busy = false;
            agent.inbox.clear();
            agent.transcript.clear();
        }
        project.mode = mode;
        let chief = project.chief().unwrap().id;
        // The real `gh` never runs in tests.
        app.gh = fake_gh(Ok(String::new())).0;
        app.push = ok_push();
        app.state.projects = vec![project];
        app.state.current = Some(0);
        (app, root, chief)
    }

    fn ask_for_repo(app: &mut App, from: AgentId) {
        let block =
            "```sugento\n[{\"do\":\"add_repo\",\"name\":\"admin\",\"why\":\"For staff.\"}]\n```";
        let (found, errors) = actions::parse(block);
        assert!(errors.is_empty());
        let _ = app.apply_actions(0, from, found);
    }

    /// Asks, then waits for the background folder work to be taken in.
    fn ask_and_wait(app: &mut App, from: AgentId) {
        ask_for_repo(app, from);
        pump(app, |app| added_lead(app).is_some());
    }

    fn open_question(app: &App, chief: AgentId) -> u64 {
        let agent = app.state.projects[0].agent(chief).unwrap();
        question::pending(agent).expect("an approval card").1.id
    }

    fn added_lead(app: &App) -> Option<AgentId> {
        app.state.projects[0].resolve("lead:admin")
    }

    #[test]
    fn autopilot_adds_a_repo_and_undo_takes_it_back() {
        let (mut app, root, chief) = repo_app("auto", model::Mode::Autopilot);
        let repos = app.state.projects[0].repos.len();
        // Busy, so the news stays in the inbox for this test to read.
        app.state.projects[0].agent_mut(chief).unwrap().busy = true;
        ask_and_wait(&mut app, chief);
        let project = &app.state.projects[0];
        assert_eq!(project.repos.len(), repos + 1);
        assert_eq!(project.repos[repos].path, root.join("admin"));
        assert!(root.join("admin").join(".git").is_dir());
        let lead = added_lead(&app).unwrap();
        let agent = project.agent(chief).unwrap();
        assert!(agent.inbox[0].contains("Brief `lead:admin`"));
        assert!(agent.transcript[0].text.starts_with("Added repo admin at "));

        // The line and its Undo survive a restart.
        let saved = serde_json::to_string(&app.state).unwrap();
        app.state = serde_json::from_str(&saved).unwrap();
        app.selected = Some(lead);
        let _ = app.update(Message::UndoRepo(lead));
        assert_eq!(app.state.projects[0].repos.len(), repos);
        assert!(added_lead(&app).is_none());
        assert!(!root.join("admin").exists());
        assert_eq!(app.selected, Some(chief));
        // A second press does nothing.
        let _ = app.update(Message::UndoRepo(lead));
        assert_eq!(app.state.projects[0].repos.len(), repos);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn removing_a_repo_keeps_the_other_typed_names_and_saved_marks() {
        let (mut app, root, chief) = repo_app("typed", model::Mode::Autopilot);
        ask_and_wait(&mut app, chief);
        let lead = added_lead(&app).unwrap();
        let repos = |app: &App| app.state.projects[0].repos.clone();
        let before = repos(&app);
        let last = before.len() - 1;
        let _ = app.update(Message::OpenSettings);
        // Text typed on row 0 and on the row about to be removed.
        let _ = app.update(Message::SetRepoName(0, "typed".into()));
        let _ = app.update(Message::SetRepoName(last, "gone".into()));
        let _ = app.update(Message::RepoWorkers(last, 1));
        assert_eq!(
            app.settings.as_ref().unwrap().saved,
            Some(Saved::Repo(before[last].path.clone()))
        );
        let _ = app.update(Message::UndoRepo(lead));
        let settings = app.settings.as_ref().unwrap();
        assert_eq!(settings.repo_names.len(), 1);
        assert_eq!(settings.repo_names[&before[0].path], "typed");
        assert!(settings.saved.is_none());
        // Save on row 0 renames that repo only.
        let _ = app.update(Message::SaveRepoName(0));
        let after = repos(&app);
        assert_eq!(after[0].name, "typed");
        for (now, old) in after[1..].iter().zip(&before[1..last]) {
            assert_eq!(now.name, old.name);
        }
        assert_eq!(
            app.settings.as_ref().unwrap().saved,
            Some(Saved::Repo(before[0].path.clone()))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn adding_a_repo_keeps_typed_names_and_a_name_never_lands_on_another_repo() {
        let (mut app, root, chief) = repo_app("addkeep", model::Mode::Autopilot);
        let before = app.state.projects[0].repos.clone();
        let _ = app.update(Message::OpenSettings);
        let _ = app.update(Message::SetRepoName(0, "typed".into()));
        ask_and_wait(&mut app, chief);
        assert!(app.state.projects[0].repos.len() > before.len());
        let settings = app.settings.as_ref().unwrap();
        assert_eq!(settings.repo_names[&before[0].path], "typed");
        let _ = app.update(Message::SaveRepoName(0));
        let repos = &app.state.projects[0].repos;
        assert_eq!(repos[0].name, "typed");
        for (now, old) in repos[1..].iter().zip(&before[1..]) {
            assert_eq!(now.name, old.name);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn removing_a_middle_repo_keeps_both_neighbours_typed_names() {
        let (mut app, root, chief) = repo_app("middle", model::Mode::Autopilot);
        ask_and_wait(&mut app, chief);
        while app.state.projects[0].repos.len() < 3 {
            let mut extra = app.state.projects[0].repos[0].clone();
            extra.path = root.join(format!("extra{}", app.state.projects[0].repos.len()));
            extra.name = format!("extra{}", app.state.projects[0].repos.len());
            app.state.projects[0].repos.push(extra);
        }
        let old = app.state.projects[0].repos.clone();
        let (a, b, c) = (
            old[0].path.clone(),
            old[1].path.clone(),
            old[2].path.clone(),
        );
        let _ = app.update(Message::OpenSettings);
        let _ = app.update(Message::SetRepoName(0, "typed-a".into()));
        let _ = app.update(Message::SetRepoName(1, "typed-b".into()));
        let _ = app.update(Message::SetRepoName(2, "typed-c".into()));
        // Row B goes away: C moves up to row 1.
        app.state.projects[0].repos.remove(1);
        app.forget_gone_repos();
        let settings = app.settings.as_ref().unwrap();
        assert_eq!(
            settings.repo_names.get(&a).map(String::as_str),
            Some("typed-a")
        );
        assert_eq!(
            settings.repo_names.get(&c).map(String::as_str),
            Some("typed-c")
        );
        assert!(!settings.repo_names.contains_key(&b));
        let _ = app.update(Message::SaveRepoName(1));
        let repos = &app.state.projects[0].repos;
        assert_eq!(repos[1].path, c);
        assert_eq!(repos[1].name, "typed-c");
        assert_eq!(repos[0].name, old[0].name);
        let settings = app.settings.as_ref().unwrap();
        assert_eq!(
            settings.repo_names.get(&a).map(String::as_str),
            Some("typed-a")
        );
        assert_eq!(settings.saved, Some(Saved::Repo(c)));
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn undo_keeps_a_folder_that_got_files() {
        let (mut app, root, chief) = repo_app("files", model::Mode::Autopilot);
        ask_and_wait(&mut app, chief);
        let work = root.join("admin").join("work.txt");
        std::fs::write(&work, "kept").unwrap();
        let lead = added_lead(&app).unwrap();
        let _ = app.update(Message::UndoRepo(lead));
        assert!(added_lead(&app).is_none());
        assert_eq!(std::fs::read_to_string(work).unwrap(), "kept");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn undo_after_a_stop_finds_its_project_by_key() {
        let (mut app, root, chief) = repo_app("key", model::Mode::Autopilot);
        ask_and_wait(&mut app, chief);
        let lead = added_lead(&app).unwrap();
        let key = app.state.projects[0].key;
        // Another project in front: the index of ours changed.
        let mut other = demo::state().projects.remove(0);
        other.key = key + 1;
        app.state.projects.insert(0, other);
        app.state.current = Some(0);
        let repos = app.state.projects[1].repos.len();
        let _ = app.update(Message::UndoAfter(key, lead));
        assert_eq!(app.state.projects[1].repos.len(), repos - 1);
        assert_eq!(app.state.current, Some(0));
        // Deleted meanwhile: nothing happens, nothing panics.
        app.state.projects.clear();
        app.state.current = None;
        let _ = app.update(Message::UndoAfter(key, lead));
        assert!(app.state.projects.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_project_cannot_go_while_a_stop_is_ending() {
        use runner::tree::tests::{runtime, started};
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let _ = app.update(Message::OpenSettings);
        let id = app.state.projects[0].chief().unwrap().id;
        let agent = app.state.projects[0].agent_mut(id).unwrap();
        agent.busy = false;
        agent.inbox.clear();
        let _ = app.answer(id, "go");
        let tree = app.turns[&(0, id)].tree.clone();
        runtime().block_on(started(&tree));
        app.halt(0, id, Halt::App);
        let projects = app.state.projects.len();
        // A stop that has not ended yet.
        let other = Tree::default();
        let _stop = runner::tree::pretend_stopping(&other);
        app.ending.push(((0, id), other));
        app.delete_project();
        assert_eq!(app.state.projects.len(), projects);
        assert!(app.settings.as_ref().unwrap().error.is_some());
    }

    #[test]
    fn a_removed_card_leaves_its_worker_ending_in_the_list() {
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let card = app.state.projects[0].cards[0].clone();
        let worker = card.worker;
        let agent = app.state.projects[0].agent_mut(worker).unwrap();
        agent.busy = false;
        agent.ready = true;
        agent.inbox.clear();
        let _ = app.answer(worker, "go");
        let tree = app.turns[&(0, worker)].tree.clone();
        runner::tree::tests::runtime().block_on(runner::tree::tests::started(&tree));
        app.demo = false;
        let _ = app.dismiss(0, card.id);
        assert!(app.state.projects[0].agent(worker).is_none());
        assert!(!app.turns.contains_key(&(0, worker)));
        let listed = app
            .ending
            .iter()
            .any(|((pi, id), _)| (*pi, *id) == (0, worker));
        assert!(listed);
        runner::tree::tests::runtime().block_on(runner::tree::ended(app.ending_of(0, worker)));
        assert!(tree.gone());
    }

    #[test]
    fn a_worker_waits_for_a_slow_lfs_answer_without_holding_the_window() {
        use iced::futures::{FutureExt, StreamExt};

        let (mut app, dir, ids, gate) = lfs_gate_app("pump", 600_000);
        let worker = ids[0];
        app.state.projects[0].deliver(worker, "lead", "go");
        let tasks = app.pump(0, None);
        assert!(tasks.units() > 0);
        assert_eq!(lfs_line(&app, worker), prompts::LFS_WAIT_LINE);

        // Poll just the lookup: polling the whole batch would also start
        // the ten-minute wake-up timer on the blocking pool.
        let runtime = runner::tree::tests::runtime();
        runtime.block_on(async {
            let mut lookup = iced_runtime::task::into_stream(lfs_look(dir.clone())).unwrap();
            assert!(lookup.next().now_or_never().is_none());
            let _ = app.pump(0, None);
            assert_eq!(prompts::lfs_answer(&dir), None);
            assert!(!app.turns.contains_key(&(0, worker)), "started too early");
            assert!(
                !app.state.projects[0]
                    .agent(worker)
                    .unwrap()
                    .inbox
                    .is_empty()
            );

            drop(gate);
            assert!(matches!(
                lookup.next().await,
                Some(iced_runtime::Action::Output(Message::LfsKnown))
            ));
            assert_eq!(prompts::lfs_answer(&dir), Some(true));
        });
        let _ = app.update(Message::LfsKnown);
        assert!(app.turns.contains_key(&(0, worker)), "did not start");
        let turn = app.last_turn;
        let _ = app.update(Message::LfsKnown);
        assert_eq!(app.last_turn, turn, "started twice");
        let _ = app.update(Message::Stop(worker));
        let ending = app.ending_of(0, worker);
        runner::tree::tests::runtime().block_on(runner::tree::ended(ending));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An app with a worker (and optionally a second one) whose repo is a
    /// temp folder that uses LFS, behind a stub git that ends only when
    /// released, with a configurable wait limit.
    fn lfs_gate_app(
        tag: &str,
        limit_ms: u64,
    ) -> (App, std::path::PathBuf, [AgentId; 2], prompts::LfsGate) {
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let worker = app.state.projects[0]
            .agents
            .iter()
            .find(|a| matches!(a.role, Role::Worker { .. }))
            .unwrap()
            .id;
        let Role::Worker { repo, .. } = app.state.projects[0].agent(worker).unwrap().role else {
            panic!("not a worker");
        };
        let dir = std::env::temp_dir().join(format!("sugento-lfs-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".gitattributes"), "*.bin filter=lfs\n").unwrap();
        app.state.projects[0].repos[repo].path = dir.clone();
        let mut copy = app.state.projects[0].agent(worker).unwrap().clone();
        copy.id = app.state.projects[0]
            .agents
            .iter()
            .map(|a| a.id)
            .max()
            .unwrap()
            + 1;
        let second = copy.id;
        app.state.projects[0].agents.push(copy);
        for id in [worker, second] {
            let agent = app.state.projects[0].agent_mut(id).unwrap();
            agent.busy = false;
            agent.ready = true;
            agent.inbox.clear();
        }
        app.demo = false;
        let gate = prompts::lfs_gate(dir.clone());
        prompts::LFS_LIMIT_TEST
            .lock()
            .unwrap()
            .push((dir.clone(), limit_ms));
        (app, dir, [worker, second], gate)
    }

    fn lfs_line(app: &App, worker: AgentId) -> String {
        let project = &app.state.projects[0];
        let Role::Worker { card, .. } = project.agent(worker).unwrap().role else {
            panic!("not a worker");
        };
        project
            .cards
            .iter()
            .find(|c| c.id == card)
            .unwrap()
            .design
            .status_line
            .clone()
    }

    #[test]
    fn workers_start_without_the_lfs_line_when_the_check_never_ends() {
        let (mut app, dir, ids, gate) = lfs_gate_app("limit", 1);
        for id in ids {
            app.state.projects[0].deliver(id, "lead", "go");
        }
        // The limit (1 ms) has not passed on the very first look.
        let _ = app.pump(0, None);
        assert_eq!(lfs_line(&app, ids[0]), prompts::LFS_WAIT_LINE);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let _ = app.update(Message::LfsKnown);
        for id in ids {
            assert!(app.turns.contains_key(&(0, id)), "did not start");
            assert!(app.state.projects[0].agent(id).unwrap().inbox.is_empty());
        }
        assert_eq!(lfs_line(&app, ids[0]), "");
        let turn = app.last_turn;
        let _ = app.update(Message::LfsKnown);
        assert_eq!(app.last_turn, turn, "started twice");
        // Later the check ends: its answer is kept for later prompts.
        drop(gate);
        assert!(prompts::lfs_scan(&dir));
        assert_eq!(prompts::lfs_answer(&dir), Some(true));
        for id in ids {
            let _ = app.update(Message::Stop(id));
            let ending = app.ending_of(0, id);
            runner::tree::tests::runtime().block_on(runner::tree::ended(ending));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_worker_started_through_the_pump_with_a_known_lfs_answer_gets_the_pull_line() {
        let (mut app, dir, ids, gate) = lfs_gate_app("known", 1);
        drop(gate);
        assert!(prompts::lfs_scan(&dir));
        app.state.projects[0].deliver(ids[0], "lead", "go");
        let _ = app.pump(0, None);
        assert!(app.turns.contains_key(&(0, ids[0])), "did not start");
        let project = &app.state.projects[0];
        let agent = project.agent(ids[0]).unwrap();
        let (text, _) = instructions_for(project, agent, false);
        assert!(text.contains("run `git lfs pull`"), "{text}");
        let _ = app.update(Message::Stop(ids[0]));
        let ending = app.ending_of(0, ids[0]);
        runner::tree::tests::runtime().block_on(runner::tree::ended(ending));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stop_while_waiting_for_the_lfs_check_clears_the_card_line() {
        let (mut app, dir, ids, _gate) = lfs_gate_app("stop", 600_000);
        app.state.projects[0].deliver(ids[0], "lead", "go");
        let _ = app.pump(0, None);
        assert_eq!(lfs_line(&app, ids[0]), prompts::LFS_WAIT_LINE);
        let _ = app.update(Message::Stop(ids[0]));
        assert_eq!(lfs_line(&app, ids[0]), "");
        assert!(!app.turns.contains_key(&(0, ids[0])), "a stop must win");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pump_does_not_restart_what_the_user_stopped() {
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let id = app.state.projects[0].chief().unwrap().id;
        let agent = app.state.projects[0].agent_mut(id).unwrap();
        agent.busy = false;
        agent.inbox.clear();
        let _ = app.answer(id, "go");
        app.demo = false;
        let _ = app.update(Message::Stop(id));
        // Autopilot and the heartbeat ask directly, with mail waiting.
        app.state.projects[0].deliver(id, "user", "again?");
        let _ = app.pump(0, None);
        let _ = app.pump(0, Some(id));
        assert!(!app.turns.contains_key(&(0, id)));
        assert!(app.state.projects[0].agent(id).unwrap().stopped_by_user);
        let ending = app.ending_of(0, id);
        runner::tree::tests::runtime().block_on(runner::tree::ended(ending));
    }

    #[test]
    fn mail_from_an_agent_wakes_an_idle_agent_but_never_a_stopped_one() {
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let id = app.state.projects[0].chief().unwrap().id;
        let agent = app.state.projects[0].agent_mut(id).unwrap();
        agent.busy = false;
        agent.inbox.clear();
        app.demo = false;
        // Idle: mail from a lead starts its turn, nobody polls.
        app.state.projects[0].deliver(id, "lead", "report");
        let _ = app.pump(0, None);
        assert!(app.turns.contains_key(&(0, id)), "mail did not wake it");
        let _ = app.update(Message::Stop(id));
        // Stopped by the user: mail from another agent does not lift it.
        app.state.projects[0].deliver(id, "lead", "more");
        let _ = app.pump(0, None);
        assert!(!app.turns.contains_key(&(0, id)));
        assert!(app.state.projects[0].agent(id).unwrap().stopped_by_user);
        // The user's own word does.
        resume::user_wrote(app.state.projects[0].agent_mut(id).unwrap());
        let _ = app.pump(0, None);
        assert!(app.turns.contains_key(&(0, id)));
        let _ = app.update(Message::Stop(id));
        let ending = app.ending_of(0, id);
        runner::tree::tests::runtime().block_on(runner::tree::ended(ending));
    }

    #[test]
    fn the_first_output_of_a_turn_is_timed_once() {
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let worker = app.state.projects[0].cards[0].worker;
        let agent = app.state.projects[0].agent_mut(worker).unwrap();
        agent.busy = false;
        agent.ready = true;
        agent.inbox.clear();
        let _ = app.answer(worker, "go");
        let number = app.turns[&(0, worker)].number;
        let answered = |app: &App| app.state.projects[0].cards[0].metrics.answered;
        let before = answered(&app);
        let _ = app.on_run(0, worker, number, RunEvent::Session("s".to_owned()));
        assert_eq!(answered(&app), before);
        let _ = app.on_run(0, worker, number, RunEvent::Delta("a".to_owned()));
        let _ = app.on_run(0, worker, number, RunEvent::Delta("b".to_owned()));
        assert_eq!(answered(&app), before + 1);
    }

    /// A demo app with one worker that has a chat to resume and mail to read.
    fn resumed_worker() -> (App, AgentId) {
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let worker = app.state.projects[0].cards[0].worker;
        let agent = app.state.projects[0].agent_mut(worker).unwrap();
        agent.busy = false;
        agent.ready = true;
        agent.inbox.clear();
        agent.session = Some("s1".to_owned());
        let _ = app.answer(worker, "go");
        (app, worker)
    }

    fn finish_with(app: &mut App, id: AgentId, events: &[RunEvent]) {
        let number = app.turns[&(0, id)].number;
        for event in events {
            let _ = app.on_run(0, id, number, event.clone());
        }
        let _ = app.on_run(0, id, number, RunEvent::Finished { error: None });
    }

    fn resent(app: &App) -> u32 {
        app.state.projects[0].cards[0].metrics.resent
    }

    fn said_empty_twice(app: &App, id: AgentId) -> bool {
        let agent = app.state.projects[0].agent(id).unwrap();
        agent.transcript.iter().any(|e| e.text == EMPTY_TWICE)
    }

    fn live_for(app: &App, id: AgentId) -> session::Live {
        let agent = app.state.projects[0].agent(id).unwrap();
        session::Live::new(&TurnRequest {
            provider: Provider::Claude,
            model: agent.spec.model.clone(),
            effort: String::new(),
            cwd: std::env::temp_dir(),
            session: None,
            prompt: String::new(),
            full_access: false,
            mcp: None,
            plugins: Vec::new(),
        })
    }

    #[test]
    fn interrupt_ends_the_turn_keeps_the_process_and_nothing_restarts_it() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id) = resumed_worker();
        let key = (0, id);
        let live = session::tests::started(0);
        live.send("slow job", true, None).unwrap();
        app.lives.insert(key, live.clone());
        app.state.projects[0].agent_mut(id).unwrap().busy = true;
        app.interrupt_by_user(0, id);
        assert!(!app.turns.contains_key(&key));
        assert!(app.lives.contains_key(&key) && !live.is_over());
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(!agent.busy && agent.stopped_by_user);
        // Mail alone does not start it again; only a message of the user.
        app.state.projects[0].deliver(id, "lead", "more work");
        let _ = app.pump(0, None);
        assert!(!app.turns.contains_key(&key));
        live.halt();
    }

    #[test]
    fn interrupt_without_a_live_turn_is_a_stop() {
        let (mut app, id) = resumed_worker();
        app.interrupt_by_user(0, id);
        assert!(!app.turns.contains_key(&(0, id)));
        assert!(app.state.projects[0].agent(id).unwrap().stopped_by_user);
        let ending = app.ending_of(0, id);
        runner::tree::tests::runtime().block_on(runner::tree::ended(ending));
    }

    #[test]
    fn idle_lives_close_and_the_cap_closes_the_longest_idle_first() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id) = resumed_worker();
        // The agent of the running turn keeps its process however old.
        let running = session::tests::started(0);
        running.pretend_idle(Duration::from_secs(3600));
        app.lives.insert((0, id), running.clone());
        let mut others = Vec::new();
        for (n, ago) in [(100, 5), (101, 900), (102, 60), (103, 500)] {
            let live = session::tests::started(0);
            live.pretend_idle(Duration::from_secs(ago));
            app.lives.insert((0, n), live.clone());
            others.push(live);
        }
        let closed = close_idle_lives(
            &mut app.lives,
            &mut app.ending,
            &app.turns,
            LIVE_IDLE,
            usize::MAX,
        );
        closed.iter().for_each(|key| assert!(*key == (0, 101)));
        assert_eq!(closed.len(), 1);
        assert!(others[1].is_over() && !running.is_over());
        // The cap: two have to go, the longest idle first.
        let closed = close_idle_lives(
            &mut app.lives,
            &mut app.ending,
            &app.turns,
            Duration::MAX,
            2,
        );
        assert_eq!(closed, vec![(0, 103), (0, 102)]);
        assert!(app.lives.contains_key(&(0, 100)) && app.lives.contains_key(&(0, id)));
        // Not a Stop: nobody is marked, and the killed trees are listed.
        assert!(!app.state.projects[0].agent(id).unwrap().stopped_by_user);
        assert!(app.ending.len() >= 3);
        app.halt_all();
    }

    #[test]
    fn a_closed_live_process_is_waited_for_before_the_next_start() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id) = resumed_worker();
        let live = session::tests::started(0);
        app.lives.insert((0, id), live.clone());
        end_live(&mut app.lives, &mut app.ending, (0, id), false);
        assert!(app.lives.is_empty());
        assert!(
            app.ending
                .iter()
                .any(|(key, tree)| *key == (0, id) && tree.same(&live.tree()))
        );
        rt.block_on(runner::tree::ended(app.ending_of(0, id)));
    }

    #[test]
    fn not_started_reads_as_a_pause_and_leaves_no_live_process() {
        let (mut app, id) = resumed_worker();
        let key = (0, id);
        app.lives.insert(key, live_for(&app, id));
        let number = app.turns[&key].number;
        let _ = app.on_run(
            0,
            id,
            number,
            RunEvent::Finished {
                error: Some(session::NOT_STARTED.to_owned()),
            },
        );
        assert!(app.lives.is_empty());
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(!agent.busy && !agent.in_flight);
        assert!(
            !agent
                .transcript
                .iter()
                .any(|e| e.text.contains("The turn failed"))
        );
        assert!(
            agent
                .transcript
                .iter()
                .any(|e| e.text.starts_with("Not started yet"))
        );
    }

    #[test]
    fn an_empty_result_closes_the_live_process_for_a_fresh_one() {
        let (mut app, id) = resumed_worker();
        let key = (0, id);
        let live = live_for(&app, id);
        app.lives.insert(key, live.clone());
        let number = app.turns[&key].number;
        let _ = app.on_run(0, id, number, RunEvent::Empty);
        assert!(app.lives.is_empty() && live.is_over());
        assert!(!app.state.projects[0].agent(id).unwrap().stopped_by_user);
    }

    /// The server still knows the token (it is revoked once this is false).
    fn token_known(f: &session::tests::token::Fixture) -> bool {
        f.server.owner(&f.attach.token).is_some()
    }

    #[test]
    fn idle_close_by_the_tick_revokes_the_token_and_deletes_its_file() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, _) = resumed_worker();
        let f = session::tests::token::fixture("app-idle", 0);
        assert!(token_known(&f) && f.attach.config.exists());
        f.live.pretend_idle(LIVE_IDLE + Duration::from_secs(1));
        app.lives.insert((0, 900), f.live.clone());
        app.ticks = 30;
        let _ = app.update(Message::Tick);
        assert!(app.lives.is_empty() && f.live.is_over());
        assert!(!token_known(&f) && !f.attach.config.exists());
    }

    #[test]
    fn a_cap_eviction_revokes_the_token_of_the_longest_idle_process() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, _) = resumed_worker();
        let f = session::tests::token::fixture("app-cap", 0);
        f.live.pretend_idle(Duration::from_secs(300));
        app.lives.insert((0, 900), f.live.clone());
        let newer = session::tests::started(0);
        newer.pretend_idle(Duration::from_secs(10));
        app.lives.insert((0, 901), newer.clone());
        let closed = close_idle_lives(
            &mut app.lives,
            &mut app.ending,
            &app.turns,
            Duration::MAX,
            1,
        );
        assert_eq!(closed, vec![(0, 900)]);
        assert!(!token_known(&f) && !f.attach.config.exists());
        assert!(!newer.is_over());
        newer.halt();
    }

    #[test]
    fn a_stop_revokes_the_token_of_an_idle_live_process() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id) = resumed_worker();
        let f = session::tests::token::fixture("app-stop", 0);
        app.lives.insert((0, id), f.live.clone());
        app.stop_by_user(0, id);
        assert!(app.lives.is_empty());
        assert!(!token_known(&f) && !f.attach.config.exists());
        assert!(app.state.projects[0].agent(id).unwrap().stopped_by_user);
    }

    #[test]
    fn an_interrupt_keeps_the_token_but_the_turn_binding_ends_with_the_turn() {
        use session::tests::token::{owner, role, who};
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id) = resumed_worker();
        let f = session::tests::token::fixture("app-interrupt", 0);
        f.live
            .send("slow job", true, Some((owner(1), role())))
            .unwrap();
        assert_eq!(who(&f), Some(1));
        app.lives.insert((0, id), f.live.clone());
        app.state.projects[0].agent_mut(id).unwrap().busy = true;
        app.interrupt_by_user(0, id);
        // The session and its token stay; no turn owns the token any more.
        assert!(!f.live.is_over() && token_known(&f) && f.attach.config.exists());
        assert_eq!(who(&f), None);
        // The next turn is bound again, and ends with its own result.
        rt.block_on(f.live.settled());
        // "slow": the fake holds this turn until released, so its end (which
        // unbinds the token) cannot come before the check below.
        f.live.send("slow", true, Some((owner(2), role()))).unwrap();
        assert_eq!(who(&f), Some(2));
        std::fs::write(&f.release, "").unwrap();
        rt.block_on(async {
            use iced::futures::StreamExt;
            tokio::time::timeout(
                Duration::from_secs(120),
                f.live.events().collect::<Vec<_>>(),
            )
            .await
            .expect("the turn was not released")
        });
        assert_eq!(who(&f), None);
        app.halt_all();
        assert!(!token_known(&f) && !f.attach.config.exists());
    }

    /// An app with live sessions on and a worker that can start; `others`
    /// live processes of other agents are open, each busy or idle.
    fn app_for_the_cap(busy: bool) -> (App, AgentId, Vec<session::Live>) {
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        app.state.projects[0].live_session = true;
        let worker = app.state.projects[0].cards[0].worker;
        let agent = app.state.projects[0].agent_mut(worker).unwrap();
        agent.busy = false;
        agent.ready = true;
        agent.inbox.clear();
        let mut open = Vec::new();
        for (n, ago) in [(900, 400), (901, 300), (902, 200), (903, 100)] {
            let live = session::tests::started(0);
            if busy {
                live.send("slow job", true, None).unwrap();
            } else {
                live.pretend_idle(Duration::from_secs(ago));
            }
            app.lives.insert((0, n), live.clone());
            open.push(live);
        }
        (app, worker, open)
    }

    #[test]
    fn a_fifth_agent_runs_alone_when_four_live_processes_have_a_turn() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, worker, open) = app_for_the_cap(true);
        app.state.projects[0].agent_mut(worker).unwrap().spec =
            ModelSpec::parse("codex:gpt-5").unwrap();
        let _ = app.answer(worker, "go");
        // It started, but without a live process: the four are untouched.
        assert!(app.turns.contains_key(&(0, worker)));
        assert_eq!(app.lives.len(), 4);
        assert!(!app.lives.contains_key(&(0, worker)));
        assert!(open.iter().all(|live| !live.is_over()));
        open.iter().for_each(session::Live::halt);
    }

    #[test]
    fn a_fifth_agent_takes_the_place_of_the_longest_idle_live_process() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, worker, open) = app_for_the_cap(false);
        app.state.projects[0].agent_mut(worker).unwrap().spec =
            ModelSpec::parse("codex:gpt-5").unwrap();
        let _ = app.answer(worker, "go");
        assert!(app.turns.contains_key(&(0, worker)));
        assert_eq!(app.lives.len(), 4);
        assert!(app.lives.contains_key(&(0, worker)));
        // The one idle longest was closed, not by a Stop; the others stay.
        assert!(!app.lives.contains_key(&(0, 900)) && open[0].is_over());
        assert!(open[1..].iter().all(|live| !live.is_over()));
        assert!(!app.state.projects[0].agent(worker).unwrap().stopped_by_user);
        app.halt_all();
    }

    #[test]
    fn a_message_to_a_busy_live_agent_cuts_the_turn_and_keeps_the_process() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id) = resumed_worker();
        let key = (0, id);
        let live = session::tests::started(0);
        live.send("slow job", true, None).unwrap();
        app.lives.insert(key, live.clone());
        app.state.projects[0].agent_mut(id).unwrap().busy = true;
        app.interrupt_for_message(0, id);
        assert!(!app.turns.contains_key(&key));
        assert!(app.lives.contains_key(&key) && !live.is_over());
        let agent = app.state.projects[0].agent(id).unwrap();
        // Not a Stop: the message that follows may start the agent at once.
        assert!(!agent.busy && !agent.stopped_by_user && resume::may_start(agent));
        assert!(
            agent
                .transcript
                .iter()
                .any(|e| e.text == "Interrupted to read your message.")
        );
        app.halt_all();
    }

    #[test]
    fn without_a_live_turn_a_message_stops_the_turn_as_before() {
        let (mut app, id) = resumed_worker();
        app.interrupt_for_message(0, id);
        assert!(!app.turns.contains_key(&(0, id)));
        assert!(!app.state.projects[0].agent(id).unwrap().stopped_by_user);
        let ending = app.ending_of(0, id);
        runner::tree::tests::runtime().block_on(runner::tree::ended(ending));
    }

    #[test]
    fn a_user_stop_after_the_cut_kills_the_process_and_nothing_restarts() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id) = resumed_worker();
        let live = session::tests::started(0);
        live.send("slow job", true, None).unwrap();
        app.lives.insert((0, id), live.clone());
        app.state.projects[0].agent_mut(id).unwrap().busy = true;
        app.interrupt_for_message(0, id);
        app.stop_by_user(0, id);
        assert!(live.is_over() && app.lives.is_empty());
        assert!(app.state.projects[0].agent(id).unwrap().stopped_by_user);
        app.state.projects[0].deliver(id, "lead", "more");
        let _ = app.pump(0, None);
        assert!(!app.turns.contains_key(&(0, id)));
    }

    /// A busy worker with an open live turn, and the lead that may tell it.
    fn busy_live_worker() -> (App, AgentId, AgentId, session::Live) {
        let (mut app, id) = resumed_worker();
        let live = session::tests::started(0);
        live.send("slow job", true, None).unwrap();
        app.lives.insert((0, id), live.clone());
        app.state.projects[0].agent_mut(id).unwrap().busy = true;
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        (app, id, lead, live)
    }

    #[test]
    fn a_message_to_a_busy_live_agent_waits_and_never_cuts_the_running_step() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id, _, live) = busy_live_worker();
        let number = app.turns[&(0, id)].number;
        let _ = app.answer(id, "later");
        // The same turn goes on; the message is a held card.
        assert_eq!(app.turns[&(0, id)].number, number);
        assert!(!live.was_cut() && !live.is_over());
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.busy && agent.inbox.is_empty());
        assert_eq!(agent.held.len(), 1);
        assert_eq!(agent.held[0].text, "later");
        live.halt();
    }

    #[test]
    fn two_queued_messages_keep_their_order_and_start_the_next_turn_on_the_same_process() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id, _, live) = busy_live_worker();
        let _ = app.answer(id, "first");
        let _ = app.answer(id, "second");
        let texts: Vec<_> = app.state.projects[0]
            .agent(id)
            .unwrap()
            .held
            .iter()
            .map(|h| h.text.clone())
            .collect();
        assert_eq!(texts, ["first", "second"]);
        // The turn ends cleanly: the held ones go out, oldest first.
        finish_with(&mut app, id, &[]);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.held.is_empty());
        let prompt = &app.turns[&(0, id)].prompt;
        let at = |word: &str| prompt.find(word).unwrap_or(usize::MAX);
        assert!(at("first") < at("second"), "{prompt}");
        assert!(!live.was_cut());
        app.halt_all();
    }

    #[test]
    fn a_tell_marked_now_cuts_a_busy_live_agent_and_a_plain_tell_does_not() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id, lead, live) = busy_live_worker();
        let to = app.state.projects[0].agent(id).unwrap().name.clone();
        let tell = |text: &str, now: bool| Action::Tell {
            to: to.clone(),
            text: text.to_owned(),
            now,
        };
        let _ = app.apply_actions(0, lead, vec![tell("when you can", false)]);
        assert!(!live.was_cut() && app.turns.contains_key(&(0, id)));
        assert!(
            app.state.projects[0]
                .agent(id)
                .unwrap()
                .inbox
                .iter()
                .any(|m| m.contains("when you can"))
        );
        let _ = app.apply_actions(0, lead, vec![tell("stop that, do this", true)]);
        assert!(live.was_cut() && !live.is_over());
        // The sender is told, in one line, what happened.
        let told = |app: &App, who: AgentId, word: &str| {
            app.state.projects[0]
                .agent(who)
                .unwrap()
                .notes
                .iter()
                .any(|n| n.contains(word))
        };
        assert!(told(&app, lead, "interrupted:"));
        assert!(!told(&app, lead, "queued:"));
        assert!(!app.turns.contains_key(&(0, id)));
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(!agent.stopped_by_user && !agent.busy);
        // Both messages are waiting, in the order they were sent.
        let inbox: Vec<_> = agent.inbox.iter().cloned().collect();
        let at = |word: &str| inbox.iter().position(|m| m.contains(word)).unwrap();
        assert!(at("when you can") < at("do this"));
        app.halt_all();
    }

    #[test]
    fn a_tell_with_now_is_read_from_a_json_action_and_defaults_to_false() {
        let plain: Action = serde_json::from_str(r#"{"do":"tell","to":"x","text":"a"}"#).unwrap();
        let urgent: Action =
            serde_json::from_str(r#"{"do":"tell","to":"x","text":"a","now":true}"#).unwrap();
        assert!(matches!(plain, Action::Tell { now: false, .. }));
        assert!(matches!(urgent, Action::Tell { now: true, .. }));
    }

    #[test]
    fn now_with_no_live_turn_cuts_nothing_and_is_a_normal_tell() {
        let (mut app, id) = resumed_worker();
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        let to = app.state.projects[0].agent(id).unwrap().name.clone();
        let number = app.turns[&(0, id)].number;
        app.state.projects[0].agent_mut(id).unwrap().busy = true;
        let tell = Action::Tell {
            to,
            text: "now please".to_owned(),
            now: true,
        };
        let _ = app.apply_actions(0, lead, vec![tell]);
        // Same turn, nobody stopped; the message waits in the inbox.
        assert_eq!(app.turns[&(0, id)].number, number);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.busy && !agent.stopped_by_user);
        assert!(agent.inbox.iter().any(|m| m.contains("now please")));
    }

    #[test]
    fn a_workers_now_to_its_lead_queues_and_cuts_nothing() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, worker) = resumed_worker();
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        let agent = app.state.projects[0].agent_mut(lead).unwrap();
        agent.busy = false;
        agent.ready = true;
        agent.inbox.clear();
        let _ = app.answer(lead, "go");
        let live = session::tests::started(0);
        live.send("slow job", true, None).unwrap();
        app.lives.insert((0, lead), live.clone());
        app.state.projects[0].agent_mut(lead).unwrap().busy = true;
        let number = app.turns[&(0, lead)].number;
        let to = app.state.projects[0].agent(lead).unwrap().name.clone();
        let tell = Action::Tell {
            to,
            text: "urgent from below".to_owned(),
            now: true,
        };
        let _ = app.apply_actions(0, worker, vec![tell]);
        assert!(!live.was_cut() && !live.is_over());
        assert_eq!(app.turns[&(0, lead)].number, number);
        let notes = &app.state.projects[0].agent(worker).unwrap().notes;
        assert!(notes.iter().any(|n| n.contains("queued:")), "{notes:?}");
        assert!(!notes.iter().any(|n| n.contains("interrupted:")));
        assert!(
            app.state.projects[0]
                .agent(lead)
                .unwrap()
                .inbox
                .iter()
                .any(|m| m.contains("urgent from below"))
        );
        app.halt_all();
    }

    #[test]
    fn a_workers_question_interrupts_a_codex_lead_and_reuses_the_chat() {
        use iced::futures::StreamExt;
        session::tests::runtime().block_on(async {
            let (mut app, worker) = resumed_worker();
            let project = &mut app.state.projects[0];
            project.live_session = true;
            let lead = project.lead_of(0).unwrap().id;
            let agent = project.agent_mut(lead).unwrap();
            agent.spec = ModelSpec::parse("codex:gpt-5").unwrap();
            agent.busy = false;
            agent.ready = true;
            agent.inbox.clear();
            agent.session = None;
            let to = agent.name.clone();
            let _ = app.answer(lead, "go");
            let key = (0, lead);
            let live = app.lives[&key].clone();
            session::tests::open_fake_codex(&live, None).await;
            live.send("slow job", true, None).unwrap();
            let mut events = Box::pin(live.events());
            let event = tokio::time::timeout(Duration::from_secs(120), events.next())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(event, RunEvent::Session(_)));
            let _ = app.on_run(0, lead, app.turns[&key].number, event);
            let tell = Action::Tell {
                to,
                text: "Which endpoint returns the users?".into(),
                now: false,
            };
            let _ = app.apply_actions(0, worker, vec![tell]);
            assert!(live.was_cut() && !app.turns.contains_key(&key));
            assert!(live.settled().await);
            let _ = app.after_change(0);
            assert!(app.turns[&key].prompt.contains("Which endpoint"));
            assert!(app.lives[&key].tree().same(&live.tree()));
            // Even once the replacement turn is interruptible, its own
            // question must not trigger another cut.
            let next = app.turns[&key].number;
            live.send("slow job", true, None).unwrap();
            let mut events = Box::pin(live.events());
            let event = tokio::time::timeout(Duration::from_secs(120), events.next())
                .await
                .unwrap()
                .unwrap();
            let _ = app.on_run(0, lead, next, event);
            let _ = app.cut_waiting_leads(Instant::now());
            assert_eq!(app.turns[&key].number, next);
            assert!(!live.is_over());
            app.halt_all();
        });
    }

    #[test]
    fn a_workers_question_cuts_its_busy_live_lead_like_a_user_message() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, worker, lead, live) = busy_live_lead();
        let to = app.state.projects[0].agent(lead).unwrap().name.clone();
        let tell = Action::Tell {
            to,
            text: "Which endpoint returns the users?".to_owned(),
            now: false,
        };
        let _ = app.apply_actions(0, worker, vec![tell]);
        assert!(live.was_cut() && !live.is_over());
        assert!(!app.turns.contains_key(&(0, lead)));
        let notes = &app.state.projects[0].agent(worker).unwrap().notes;
        assert!(
            notes.iter().any(|n| n.contains("interrupted:")),
            "{notes:?}"
        );
        let agent = app.state.projects[0].agent(lead).unwrap();
        assert!(!agent.busy && !agent.stopped_by_user);
        assert!(agent.inbox.iter().any(|m| m.contains("Which endpoint")));
        assert!(agent.transcript.iter().any(|e| e.text == QUESTION_CUT));
        app.halt_all();
    }

    fn busy_live_lead() -> (App, AgentId, AgentId, session::Live) {
        let (mut app, worker) = resumed_worker();
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        let agent = app.state.projects[0].agent_mut(lead).unwrap();
        agent.busy = false;
        agent.ready = true;
        agent.inbox.clear();
        let _ = app.answer(lead, "go");
        let live = session::tests::started(0);
        live.send("slow job", true, None).unwrap();
        app.lives.insert((0, lead), live.clone());
        app.state.projects[0].agent_mut(lead).unwrap().busy = true;
        (app, worker, lead, live)
    }

    #[test]
    fn a_question_left_waiting_cuts_the_leads_step_on_the_tick() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, worker, lead, live) = busy_live_lead();
        app.state.projects[0].live_session = true;
        let key = (0, lead);
        let number = app.turns[&key].number;
        // The question came while an earlier cut was still open, so it could
        // not cut the step then and waits in the inbox, ahead of older mail.
        let project = &mut app.state.projects[0];
        let name = project.agent(worker).unwrap().name.clone();
        project.deliver(lead, "lead:api", "The API moved to v2.");
        project.deliver_question(lead, &name, "Which endpoint returns the users?", None);
        let inbox = &app.state.projects[0].agent(lead).unwrap().inbox;
        assert!(inbox[0].contains("Which endpoint"), "{inbox:?}");
        let _ = app.cut_waiting_leads(Instant::now());
        assert!(live.was_cut());
        let agent = app.state.projects[0].agent(lead).unwrap();
        assert!(agent.transcript.iter().any(|e| e.text == QUESTION_CUT));
        // The restored user prompt stays ahead of the question.
        let turn = &app.turns[&key];
        let user = turn.prompt.find("[from user] go").unwrap();
        assert!(user < turn.prompt.find("Which endpoint").unwrap());
        assert_ne!(turn.number, number);
        assert_eq!(turn.prompt.matches("Which endpoint").count(), 1);
        assert!(turn.prompt.find("Which endpoint") < turn.prompt.find("The API moved"));
        // Read now: the tick does not cut for it again.
        let next = turn.number;
        assert!(app.state.projects[0].agent(lead).unwrap().inbox.is_empty());
        let _ = app.cut_waiting_leads(Instant::now());
        assert_eq!(app.turns[&key].number, next);
        app.halt_all();
    }

    #[test]
    fn a_lead_step_over_ten_minutes_is_cut_to_read_waiting_mail() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, _worker, lead, live) = busy_live_lead();
        app.state.projects[0].live_session = true;
        let key = (0, lead);
        let number = app.turns[&key].number;
        let started = app.turns[&key].sent;
        let ten_minutes = started + Duration::from_secs(route::LONG_STEP);
        // First output and wall-clock changes must not reset or age the step.
        let _ = app.on_run(0, lead, number, RunEvent::Text("Still working.".into()));
        app.state.projects[0].agent_mut(lead).unwrap().turn_started = 0;
        assert!(app.cut_waiting_leads(ten_minutes).is_empty());
        app.state.projects[0].deliver(lead, "lead:api", "The API moved to v2.");
        let _ = app.cut_waiting_leads(ten_minutes - Duration::from_millis(1));
        assert!(!live.was_cut());
        assert_eq!(app.turns[&key].number, number);
        // Ten minutes in, with mail waiting: cut, and told to carry on.
        let _ = app.cut_waiting_leads(ten_minutes);
        assert!(live.was_cut());
        let agent = app.state.projects[0].agent(lead).unwrap();
        assert!(agent.transcript.iter().any(|e| e.text == LONG_STEP_CUT));
        let turn = &app.turns[&key];
        assert_ne!(turn.number, number);
        assert!(turn.prompt.contains(CARRY_ON) && turn.prompt.contains("The API moved"));
        app.halt_all();
    }

    #[test]
    fn a_question_to_a_lead_without_a_live_process_is_read_first_when_its_step_ends() {
        let (mut app, worker) = resumed_worker();
        let project = &mut app.state.projects[0];
        project.live_session = false;
        let lead = project.lead_of(0).unwrap().id;
        let agent = project.agent_mut(lead).unwrap();
        agent.busy = false;
        agent.ready = true;
        agent.inbox.clear();
        let to = agent.name.clone();
        let _ = app.answer(lead, "go");
        let key = (0, lead);
        assert!(app.turns.contains_key(&key) && !app.lives.contains_key(&key));
        let number = app.turns[&key].number;
        app.state.projects[0].deliver(lead, "lead:api", "The API moved to v2.");
        let tell = Action::Tell {
            to,
            text: "Which endpoint returns the users?".into(),
            now: false,
        };
        let _ = app.apply_actions(0, worker, vec![tell]);
        // Its step can't be cut: it runs on, with the question first in line.
        let _ = app.cut_waiting_leads(Instant::now());
        assert_eq!(app.turns[&key].number, number);
        let inbox = &app.state.projects[0].agent(lead).unwrap().inbox;
        assert!(inbox[0].contains("Which endpoint"), "{inbox:?}");
        // The step ends: the next one starts at once and reads it first.
        finish_with(
            &mut app,
            lead,
            &[RunEvent::Text("Planned the work.".into())],
        );
        let prompt = &app.turns[&key].prompt;
        let ask = prompt.find("Which endpoint").unwrap();
        assert!(ask < prompt.find("The API moved").unwrap(), "{prompt}");
    }

    #[test]
    fn a_question_waits_for_a_streaming_or_pending_action() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, worker, lead, live) = busy_live_lead();
        let number = app.turns[&(0, lead)].number;
        let to = app.state.projects[0].agent(lead).unwrap().name.clone();
        let block = "```sugento\n{\"do\":\"report\",\"text\":\"ready\"}\n```";
        for (text, event) in [
            ("Which branch?", RunEvent::Delta("```sug".into())),
            ("أي فرع؟", RunEvent::Delta("ento\n{".into())),
            ("Which endpoint?", RunEvent::Text(block.into())),
        ] {
            let _ = app.on_run(0, lead, number, event);
            let tell = Action::Tell {
                to: to.clone(),
                text: text.into(),
                now: false,
            };
            let _ = app.apply_actions(0, worker, vec![tell]);
            let later = Instant::now() + Duration::from_secs(route::LONG_STEP);
            let _ = app.cut_waiting_leads(later);
            assert!(!live.was_cut());
            assert!(
                app.state.projects[0]
                    .agent(lead)
                    .unwrap()
                    .inbox
                    .iter()
                    .any(|m| m.contains(text))
            );
        }
        let agent = app.state.projects[0].agent(lead).unwrap();
        assert_eq!(agent.outbox.waiting().count(), 1);
        app.halt_all();
    }

    #[test]
    fn a_finished_task_is_kept_for_the_lead_and_starts_no_turn() {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        let worker = app.state.projects[0].cards[0].worker;
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        app.state.projects[0].agent_mut(lead).unwrap().inbox.clear();
        let done = Action::Done {
            summary: "Added the page; PR #4.".into(),
        };
        let _ = app.apply_actions(0, worker, vec![done.clone(), done]);
        let agent = app.state.projects[0].agent(lead).unwrap();
        assert!(agent.inbox.is_empty(), "{:?}", agent.inbox);
        assert_eq!(
            agent
                .notes
                .iter()
                .filter(|n| n.contains("Task finished"))
                .count(),
            1
        );
        // It still shows in the lead's chat.
        assert_eq!(
            agent
                .transcript
                .iter()
                .filter(|e| e.text.contains("Added the page"))
                .count(),
            1
        );
        // A question from the same worker still wakes it.
        let to = agent.name.clone();
        let ask = Action::Tell {
            to,
            text: "Shall I also add the test?".into(),
            now: false,
        };
        let _ = app.apply_actions(0, worker, vec![ask]);
        let agent = app.state.projects[0].agent(lead).unwrap();
        assert!(agent.inbox.iter().any(|m| m.contains("Shall I")));
    }

    #[test]
    fn tracked_news_survives_reload_once_and_a_follow_up_answer_wakes_the_lead() {
        let mut app = queue_app(0);
        let _ = app.start_queued(0);
        let project = &mut app.state.projects[0];
        let lead = project.lead_of(0).unwrap().id;
        let to = project.agent(lead).unwrap().name.clone();
        project.agent_mut(lead).unwrap().inbox.clear();
        let card = &mut project.cards[0];
        card.pr = Some(PrInfo {
            number: 4,
            branch: card.branch.clone(),
            state: "OPEN".into(),
            review: String::new(),
            mergeable: "UNKNOWN".into(),
            checks_total: 1,
            checks_passed: 1,
            checks_failed: 0,
        });
        let worker = card.worker;
        let agent = project.agent_mut(worker).unwrap();
        agent.turn_mail = agent.mail_ids(agent.inbox.iter());
        agent.inbox.clear();
        let assignment = answers(project, worker, lead).unwrap();
        let news = Action::Tell {
            to: to.clone(),
            text: "PR open, checks green".into(),
            now: false,
        };
        let _ = app.apply_actions(0, worker, vec![news.clone()]);
        let saved = serde_json::to_vec(&app.state.projects[0]).unwrap();
        let project = &mut app.state.projects[0];
        *project = serde_json::from_slice(&saved).unwrap();
        let index = project.agents.iter().position(|a| a.id == lead).unwrap();
        let agent = &project.agents[index];
        assert!(agent.inbox.is_empty());
        let entry = agent.transcript.last().unwrap();
        assert_eq!(entry.reply_to, Some(assignment));
        let id = entry.mail.unwrap();
        project.deliver(lead, "user", "next");
        let (notes, mail) = thread_brief::take(project, index);
        let prompt = turn_prompt(String::new(), false, &notes, &mail);
        assert_eq!(prompt.matches("PR open, checks green").count(), 1);
        assert!(project.agents[index].mail_ids(notes.iter()).contains(&id));
        let (notes, mail) = thread_brief::take(project, index);
        assert!(notes.is_empty() && mail.is_empty());

        project.deliver(worker, &to, "How are checks?");
        let agent = project.agent_mut(worker).unwrap();
        agent.turn_mail = agent.mail_ids(agent.inbox.iter());
        let _ = app.apply_actions(0, worker, vec![news]);
        let agent = app.state.projects[0].agent(lead).unwrap();
        assert!(
            agent
                .inbox
                .iter()
                .any(|m| m.contains("PR open, checks green"))
        );
    }

    #[test]
    fn now_goes_only_downward() {
        let chief = Role::Chief;
        let lead = |repo| Role::Lead { repo };
        let worker = |repo| Role::Worker { repo, card: 1 };
        assert!(sends_down(&chief, &lead(0)) && sends_down(&chief, &worker(1)));
        assert!(sends_down(&lead(0), &worker(0)));
        assert!(!sends_down(&lead(0), &worker(1)), "not its own worker");
        assert!(!sends_down(&lead(0), &lead(1)) && !sends_down(&lead(0), &chief));
        assert!(!sends_down(&worker(0), &lead(0)) && !sends_down(&worker(0), &worker(0)));
        assert!(!sends_down(&worker(0), &chief));
    }

    #[test]
    fn a_message_queued_behind_a_turn_that_fails_still_goes_out_without_resume() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id, _, live) = busy_live_worker();
        let _ = app.answer(id, "plain message");
        // A card the user chose to hold stays held.
        app.state.projects[0].agent_mut(id).unwrap().hold(
            "my card".to_owned(),
            model::Thread::General,
            Vec::new(),
        );
        let number = app.turns[&(0, id)].number;
        let _ = app.on_run(
            0,
            id,
            number,
            RunEvent::Finished {
                error: Some("The agent's tool stopped.".to_owned()),
            },
        );
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.hold_paused, "the failed turn pauses the held cards");
        assert!(agent.held.iter().all(|h| h.text != "plain message"));
        assert!(agent.held.iter().any(|h| h.text == "my card"));
        let said = agent.transcript.iter().any(|e| e.text == "plain message")
            || agent.inbox.iter().any(|m| m.contains("plain message"))
            || app
                .turns
                .get(&(0, id))
                .is_some_and(|t| t.prompt.contains("plain message"));
        assert!(said, "the queued message was not delivered");
        live.halt();
    }

    #[test]
    fn a_stop_keeps_a_queued_message_from_going_out() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id, _, _) = busy_live_worker();
        let _ = app.answer(id, "plain message");
        app.stop_by_user(0, id);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.stopped_by_user && agent.held.len() == 1);
        let _ = app.pump(0, None);
        assert!(!app.turns.contains_key(&(0, id)));
    }

    #[test]
    fn the_fallback_token_is_new_and_carries_the_repo_servers() {
        let dir = std::env::temp_dir().join(format!("sugento-fresh-{}", std::process::id()));
        let (server, _listener) = mcp::Server::bind(dir.clone()).unwrap();
        let owner = mcp::Owner {
            project: 0,
            agent: 7,
            turn: 3,
        };
        let role = Role::Worker { repo: 0, card: 1 };
        let make = fresh_pass(
            server.clone(),
            owner,
            role,
            Provider::Claude,
            Some(r#"{"mcpServers":{"repo":{"type":"http","url":"http://x"}}}"#.to_owned()),
        );
        let pass = make().expect("no token was made");
        let attach = pass.attach();
        assert!(server.owner(&attach.token).is_some());
        assert!(attach.config.exists());
        assert!(attach.project.as_ref().is_some_and(|file| file.exists()));
        // Dropping it (the turn's end) revokes it and removes the files.
        let files = (attach.config.clone(), attach.project.clone().unwrap());
        drop(pass);
        assert!(server.owner(&attach.token).is_none());
        assert!(!files.0.exists() && !files.1.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_turn_on_the_per_turn_runner_waits_for_the_killed_live_process_first() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        // Live sessions are off (they were switched off after the last turn).
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let worker = app.state.projects[0].cards[0].worker;
        let agent = app.state.projects[0].agent_mut(worker).unwrap();
        agent.busy = false;
        agent.ready = true;
        agent.inbox.clear();
        assert!(!app.state.projects[0].live_session);
        let live = session::tests::started(0);
        app.lives.insert((0, worker), live.clone());
        let _ = app.answer(worker, "go");
        assert!(live.is_over() && app.lives.is_empty());
        // The killed tree is listed, and the turn waits for it.
        assert_eq!(app.turns[&(0, worker)].waits_for, 1);
        app.halt_all();
    }

    #[test]
    fn a_turn_that_runs_alone_because_the_cap_is_full_also_waits() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, worker, open) = app_for_the_cap(true);
        // This agent's own process does not fit any more (another model), so
        // it is killed; the four others have a turn, so no new one is made.
        let own = session::tests::started(0);
        app.lives.insert((0, worker), own.clone());
        let _ = app.answer(worker, "go");
        assert!(own.is_over());
        assert!(!app.lives.contains_key(&(0, worker)));
        assert_eq!(app.turns[&(0, worker)].waits_for, 1);
        open.iter().for_each(session::Live::halt);
    }

    #[test]
    fn the_orchestrators_now_to_a_lead_with_a_live_turn_interrupts_and_says_so() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, _) = resumed_worker();
        let chief = app.state.projects[0].chief().unwrap().id;
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        let agent = app.state.projects[0].agent_mut(lead).unwrap();
        agent.busy = false;
        agent.ready = true;
        agent.inbox.clear();
        let _ = app.answer(lead, "go");
        let live = session::tests::started(0);
        live.send("slow job", true, None).unwrap();
        app.lives.insert((0, lead), live.clone());
        app.state.projects[0].agent_mut(lead).unwrap().busy = true;
        let to = app.state.projects[0].agent(lead).unwrap().name.clone();
        let tell = Action::Tell {
            to,
            text: "change of plan".to_owned(),
            now: true,
        };
        let _ = app.apply_actions(0, chief, vec![tell]);
        assert!(live.was_cut() && !live.is_over());
        let notes = &app.state.projects[0].agent(chief).unwrap().notes;
        assert!(
            notes.iter().any(|n| n.contains("interrupted:")),
            "{notes:?}"
        );
        app.halt_all();
    }

    #[test]
    fn the_users_send_now_interrupts_a_live_turn_and_the_chat_says_so() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id, _, live) = busy_live_worker();
        let _ = app.answer(id, "do it now");
        let card = app.state.projects[0].agent(id).unwrap().held[0].id;
        let _ = app.held(id, card, HeldAct::Steer);
        // Cut (the new turn then starts as on any agent; this project has
        // live sessions off, so that start closes the old process).
        assert!(live.was_cut());
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.held.is_empty());
        assert!(
            agent
                .transcript
                .iter()
                .any(|e| e.text == "Interrupted to read your message.")
        );
        assert!(
            agent.inbox.iter().any(|m| m.contains("do it now")) || app.turns.contains_key(&(0, id))
        );
        app.halt_all();
    }

    fn told(app: &App, who: AgentId, word: &str) -> bool {
        app.state.projects[0]
            .agent(who)
            .unwrap()
            .notes
            .iter()
            .any(|n| n.contains(word))
    }

    fn now_tell(app: &App, to: AgentId, text: &str) -> Action {
        Action::Tell {
            to: app.state.projects[0].agent(to).unwrap().name.clone(),
            text: text.to_owned(),
            now: true,
        }
    }

    #[test]
    fn two_now_in_a_row_cut_once_and_the_second_is_queued_without_a_halt() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id, lead, live) = busy_live_worker();
        let first = now_tell(&app, id, "first");
        let _ = app.apply_actions(0, lead, vec![first]);
        assert!(live.was_cut() && !app.turns.contains_key(&(0, id)));
        assert!(told(&app, lead, "interrupted:"));
        // The new turn is waiting for the cut turn's result (the process is
        // still cut) and the agent is busy again.
        let agent = app.state.projects[0].agent_mut(id).unwrap();
        agent.busy = true;
        let second = now_tell(&app, id, "second");
        let _ = app.apply_actions(0, lead, vec![second]);
        assert!(!live.is_over(), "the second now halted the process");
        assert!(!app.state.projects[0].agent(id).unwrap().stopped_by_user);
        assert!(told(&app, lead, "queued:"));
        let agent = app.state.projects[0].agent(id).unwrap();
        let at = |word: &str| agent.inbox.iter().position(|m| m.contains(word)).unwrap();
        assert!(at("first") < at("second"));
        app.halt_all();
    }

    #[test]
    fn now_while_the_cut_is_still_open_halts_nothing() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id) = resumed_worker();
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        let live = session::tests::started(0);
        live.send("slow mute", true, None).unwrap();
        assert!(live.interrupt());
        app.lives.insert((0, id), live.clone());
        app.state.projects[0].agent_mut(id).unwrap().busy = true;
        let number = app.turns[&(0, id)].number;
        let tell = now_tell(&app, id, "again");
        let _ = app.apply_actions(0, lead, vec![tell]);
        assert!(!live.is_over() && app.lives.contains_key(&(0, id)));
        assert_eq!(app.turns[&(0, id)].number, number);
        assert!(told(&app, lead, "queued:") && !told(&app, lead, "interrupted:"));
        app.halt_all();
    }

    #[test]
    fn now_while_the_turn_runs_on_the_per_turn_runner_kills_nothing() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id) = resumed_worker();
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        // The process closed and the turn runs elsewhere; the closed entry is
        // still listed until the turn ends.
        let live = session::tests::started(0);
        live.close();
        app.lives.insert((0, id), live.clone());
        app.state.projects[0].agent_mut(id).unwrap().busy = true;
        let number = app.turns[&(0, id)].number;
        let tell = now_tell(&app, id, "now please");
        let _ = app.apply_actions(0, lead, vec![tell]);
        // The turn is untouched: not cut, not stopped, nothing ending.
        assert_eq!(app.turns[&(0, id)].number, number);
        assert!(app.ending.iter().all(|(key, _)| *key != (0, id)));
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.busy && !agent.stopped_by_user);
        assert!(told(&app, lead, "queued:"));
        assert!(agent.inbox.iter().any(|m| m.contains("now please")));
        app.halt_all();
    }

    #[test]
    fn the_users_send_now_that_cannot_cut_halts_nothing_and_queues() {
        let rt = session::tests::runtime();
        let _guard = rt.enter();
        let (mut app, id) = resumed_worker();
        let live = session::tests::started(0);
        live.send("slow mute", true, None).unwrap();
        assert!(live.interrupt());
        app.lives.insert((0, id), live.clone());
        app.state.projects[0].agent_mut(id).unwrap().busy = true;
        app.state.projects[0].agent_mut(id).unwrap().hold(
            "do it now".to_owned(),
            model::Thread::General,
            Vec::new(),
        );
        let card = app.state.projects[0].agent(id).unwrap().held[0].id;
        let number = app.turns[&(0, id)].number;
        let _ = app.held(id, card, HeldAct::Steer);
        assert!(!live.is_over() && app.lives.contains_key(&(0, id)));
        assert_eq!(app.turns[&(0, id)].number, number);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.busy && !agent.stopped_by_user);
        assert!(agent.inbox.iter().any(|m| m.contains("do it now")));
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.contains("could not be cut"))
        );
        app.halt_all();
    }

    #[test]
    fn the_heartbeat_reads_the_live_sessions_tree_for_a_live_turn() {
        let (mut app, id) = resumed_worker();
        let key = (0, id);
        let own = app.turns[&key].tree.clone();
        assert!(app.watched_tree(key, &app.turns[&key]).same(&own));
        let live = live_for(&app, id);
        app.lives.insert(key, live.clone());
        let watched = app.watched_tree(key, &app.turns[&key]);
        assert!(watched.same(&live.tree()) && !watched.same(&own));
        // A closed one is not watched: the turn's own tree is.
        live.close();
        assert!(app.watched_tree(key, &app.turns[&key]).same(&own));
    }

    fn live_turn(app: &mut App, id: AgentId) -> session::Live {
        let live = live_for(app, id);
        app.lives.insert((0, id), live.clone());
        app.turns.get_mut(&(0, id)).unwrap().live = true;
        live
    }

    #[test]
    fn every_live_error_falls_back_with_one_log_line() {
        // Start fails, the process dies, an interrupt times out: each ends the
        // turn with an error.
        for error in [
            "could not start",
            "The agent's tool stopped.",
            "interrupt timed out",
        ] {
            let (mut app, id) = resumed_worker();
            let live = live_turn(&mut app, id);
            // The process is gone: closed, or dead.
            live.close();
            let number = app.turns[&(0, id)].number;
            let _ = app.on_run(
                0,
                id,
                number,
                RunEvent::Finished {
                    error: Some(error.to_owned()),
                },
            );
            assert!(app.live_off.contains(&(0, id)), "{error}");
            assert_eq!(app.live_lines.len(), 1, "{error}");
            assert!(app.live_lines[0].contains(error));
            assert!(app.live_lines[0].len() <= 200, "{}", app.live_lines[0]);
            assert!(live.is_over() && !app.lives.contains_key(&(0, id)));
            assert!(
                !app.notice.as_deref().is_some_and(|n| n.contains("live")),
                "no live dialog: {error}"
            );
        }
        // Tools that do not connect.
        let (mut app, id) = resumed_worker();
        live_turn(&mut app, id);
        app.turns.get_mut(&(0, id)).unwrap().tools = true;
        let number = app.turns[&(0, id)].number;
        let _ = app.on_run(0, id, number, RunEvent::Tools(false));
        let _ = app.on_run(0, id, number, RunEvent::Finished { error: None });
        assert!(app.live_off.contains(&(0, id)));
        assert_eq!(app.live_lines.len(), 1);
    }

    #[test]
    fn an_interrupt_timeout_turns_live_off_for_that_agent_with_one_log_line() {
        let (mut app, id) = resumed_worker();
        finish_with(&mut app, id, &[]);
        let live = live_for(&app, id);
        app.lives.insert((0, id), live.clone());
        live.mark_timed_out_for_test();
        app.state.projects[0].deliver(id, "user", "next");
        let _ = app.after_change(0);
        assert!(app.live_off.contains(&(0, id)));
        assert_eq!(app.live_lines.len(), 1);
        assert!(app.live_lines[0].contains("interrupt"));
        assert!(
            !app.lives.contains_key(&(0, id)),
            "the next turn runs per message"
        );
        assert!(app.turns.contains_key(&(0, id)));
    }

    #[test]
    fn a_usage_limit_or_overload_keeps_the_agent_live() {
        for error in [
            "Claude usage limit reached. Resets at 5pm.",
            "API Error: 529 overloaded",
        ] {
            let (mut app, id) = resumed_worker();
            let live = live_turn(&mut app, id);
            let number = app.turns[&(0, id)].number;
            // The process is alive and answered with an error result.
            let _ = app.on_run(
                0,
                id,
                number,
                RunEvent::Finished {
                    error: Some(error.to_owned()),
                },
            );
            assert!(
                app.live_off.is_empty() && app.live_lines.is_empty(),
                "{error}"
            );
            // The healthy process was not marked as gone by the fallback.
            assert!(!live.timed_out());
        }
    }

    #[test]
    fn gemini_agents_never_get_a_live_session() {
        for spec in ["gemini:gemini-2.5-pro"] {
            let (mut app, id) = resumed_worker();
            finish_with(&mut app, id, &[]);
            app.state.projects[0].live_session = true;
            app.state.projects[0].agent_mut(id).unwrap().spec = ModelSpec::parse(spec).unwrap();
            app.state.projects[0].deliver(id, "user", "next");
            let _ = app.after_change(0);
            assert!(app.turns.contains_key(&(0, id)), "{spec}");
            assert!(!app.turns[&(0, id)].live, "{spec}");
            assert!(app.lives.is_empty(), "{spec}");
        }
    }

    #[test]
    fn codex_agents_get_a_live_session_unless_it_is_off() {
        for on in [true, false] {
            let (mut app, id) = resumed_worker();
            finish_with(&mut app, id, &[]);
            app.state.projects[0].live_session = on;
            app.state.projects[0].agent_mut(id).unwrap().spec =
                ModelSpec::parse("codex:gpt-5").unwrap();
            app.state.projects[0].deliver(id, "user", "next");
            let _ = app.after_change(0);
            assert!(app.turns.contains_key(&(0, id)));
            assert_eq!(app.turns[&(0, id)].live, on);
            assert_eq!(app.lives.len(), usize::from(on));
            // Closing the app ends it like a Claude process.
            app.halt_all();
            assert!(app.lives.is_empty());
        }
    }

    #[test]
    fn a_finished_codex_worker_releases_its_live_slot() {
        let (mut app, id) = resumed_worker();
        finish_with(&mut app, id, &[]);
        app.state.projects[0].live_session = true;
        app.state.projects[0].agent_mut(id).unwrap().spec =
            ModelSpec::parse("codex:gpt-5").unwrap();
        let _ = app.answer(id, "go");
        let live = app.lives[&(0, id)].clone();
        app.state.projects[0].cards[0].done = true;
        finish_with(&mut app, id, &[]);
        assert!(live.is_over() && !app.lives.contains_key(&(0, id)));
        assert!(!app.live_off.contains(&(0, id)));
    }

    #[test]
    fn a_clean_live_turn_stays_live_and_a_stop_is_not_an_error() {
        let (mut app, id) = resumed_worker();
        live_turn(&mut app, id);
        finish_with(&mut app, id, &[]);
        assert!(app.live_off.is_empty() && app.live_lines.is_empty());
        // A stopped turn's late error is dropped: no fallback line.
        let (mut app, id) = resumed_worker();
        live_turn(&mut app, id);
        let number = app.turns[&(0, id)].number;
        app.turns.remove(&(0, id));
        let _ = app.on_run(
            0,
            id,
            number,
            RunEvent::Finished {
                error: Some("Stopped.".to_owned()),
            },
        );
        assert!(app.live_off.is_empty() && app.live_lines.is_empty());
    }

    #[test]
    fn closing_the_app_stops_idle_live_sessions_too() {
        let (mut app, id) = resumed_worker();
        finish_with(&mut app, id, &[]);
        app.turns.clear();
        let live = live_for(&app, id);
        app.lives.insert((0, id), live.clone());
        app.halt_all();
        assert!(app.lives.is_empty());
        assert!(live.is_over());
        // The app's own reason: nobody counts as stopped by the user.
        assert!(!app.state.projects[0].agent(id).unwrap().stopped_by_user);
    }

    #[test]
    fn an_empty_resumed_turn_is_sent_again_once() {
        let (mut app, id) = resumed_worker();
        let first = app.turns[&(0, id)].number;
        finish_with(&mut app, id, &[RunEvent::Empty]);
        // A new turn runs with the same message; it is counted.
        let second = app.turns[&(0, id)].number;
        assert_ne!(first, second);
        assert_eq!(resent(&app), 1);
        assert!(app.turns[&(0, id)].resumed);
        // Empty again: no third try, and the chat says so.
        finish_with(&mut app, id, &[RunEvent::Empty]);
        assert!(!app.turns.contains_key(&(0, id)));
        assert_eq!(resent(&app), 1);
        assert!(said_empty_twice(&app, id));
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(!agent.stopped_by_user && !agent.resume.resent);
    }

    #[test]
    fn the_resend_carries_the_same_messages_thread_and_starter() {
        let (mut app, id) = resumed_worker();
        let agent = app.state.projects[0].agent_mut(id).unwrap();
        agent.turn_thread = model::Thread::Card(7);
        let starter = agent.turn_user_entry;
        let first = app.turns[&(0, id)].prompt.clone();
        assert!(first.contains("go"));
        // Held cards wait for a clean end.
        app.state.projects[0].agent_mut(id).unwrap().hold(
            "later".to_owned(),
            model::Thread::General,
            Vec::new(),
        );
        finish_with(&mut app, id, &[RunEvent::Empty]);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert_eq!(agent.turn_thread, model::Thread::Card(7));
        assert_eq!(agent.turn_user_entry, starter);
        assert_eq!(agent.held.len(), 1);
        assert_eq!(app.turns[&(0, id)].prompt, first);
        // A clean end of the resend lets the held card go.
        finish_with(&mut app, id, &[RunEvent::Text("ok".to_owned())]);
        let agent = app.state.projects[0].agent(id).unwrap();
        assert!(agent.held.is_empty());
        assert_eq!(resent(&app), 1);
    }

    #[test]
    fn an_interrupted_resend_is_forgotten() {
        let (mut app, id) = resumed_worker();
        finish_with(&mut app, id, &[RunEvent::Empty]);
        assert!(app.state.projects[0].agent(id).unwrap().resume.resent);
        app.interrupt(0, id);
        assert!(!app.state.projects[0].agent(id).unwrap().resume.resent);
    }

    #[test]
    fn a_stop_during_the_resend_starts_nothing_more() {
        let (mut app, id) = resumed_worker();
        finish_with(&mut app, id, &[RunEvent::Empty]);
        let resend = app.turns[&(0, id)].number;
        app.demo = false;
        let _ = app.update(Message::Stop(id));
        assert!(!app.turns.contains_key(&(0, id)));
        // The old turn's last events arrive late: nothing starts.
        let _ = app.on_run(0, id, resend, RunEvent::Empty);
        let _ = app.on_run(0, id, resend, RunEvent::Finished { error: None });
        let _ = app.pump(0, None);
        assert!(!app.turns.contains_key(&(0, id)));
        assert!(app.state.projects[0].agent(id).unwrap().stopped_by_user);
        let ending = app.ending_of(0, id);
        runner::tree::tests::runtime().block_on(runner::tree::ended(ending));
    }

    #[test]
    fn a_stop_before_an_empty_turn_ends_is_not_overridden() {
        let (mut app, id) = resumed_worker();
        // The stop is marked but the turn's events still reach the app.
        let number = app.turns[&(0, id)].number;
        let _ = app.on_run(0, id, number, RunEvent::Empty);
        app.state.projects[0].agent_mut(id).unwrap().stopped_by_user = true;
        let _ = app.on_run(0, id, number, RunEvent::Finished { error: None });
        assert!(!app.turns.contains_key(&(0, id)));
        assert_eq!(resent(&app), 0);
        assert!(app.state.projects[0].agent(id).unwrap().stopped_by_user);
    }

    #[test]
    fn normal_turns_are_not_sent_again() {
        // Text came before the empty result: not resent.
        let (mut app, id) = resumed_worker();
        finish_with(
            &mut app,
            id,
            &[RunEvent::Text("hi".to_owned()), RunEvent::Empty],
        );
        assert!(!app.turns.contains_key(&(0, id)));
        assert_eq!(resent(&app), 0);
        // No empty result: not resent.
        let (mut app, id) = resumed_worker();
        finish_with(&mut app, id, &[RunEvent::Session("s1".to_owned())]);
        assert!(!app.turns.contains_key(&(0, id)));
        assert_eq!(resent(&app), 0);
        // A first turn (no chat to resume): not resent.
        let (mut app, id) = resumed_worker();
        app.turns.get_mut(&(0, id)).unwrap().resumed = false;
        finish_with(&mut app, id, &[RunEvent::Empty]);
        assert!(!app.turns.contains_key(&(0, id)));
        assert_eq!(resent(&app), 0);
    }

    #[test]
    fn stop_kills_the_tree_of_the_turn() {
        use runner::tree::tests::{ended, runtime, started};
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let id = app.state.projects[0].chief().unwrap().id;
        let agent = app.state.projects[0].agent_mut(id).unwrap();
        agent.busy = false;
        agent.inbox.clear();
        let _ = app.answer(id, "go");
        runtime().block_on(async {
            let (_child, mut output) = started(&app.turns[&(0, id)].tree).await;
            // The demo ignores the button.
            app.demo = false;
            let _ = app.update(Message::Stop(id));
            assert!(ended(&mut output).await);
        });
        assert!(app.state.projects[0].agent(id).unwrap().stopped_by_user);
        // Mail from the team does not wake it.
        app.state.projects[0].deliver(id, "system", "carry on");
        let _ = app.after_change(0);
        assert!(!app.turns.contains_key(&(0, id)));
        runtime().block_on(runner::tree::ended(app.ending_of(0, id)));
        assert!(app.ending_of(0, id).is_empty());
    }

    #[test]
    fn an_automatic_stop_is_not_a_stop_by_the_user() {
        let mut app = test_app();
        app.demo = true;
        app.state = demo::state();
        app.state.current = Some(0);
        let id = app.state.projects[0].chief().unwrap().id;
        let agent = app.state.projects[0].agent_mut(id).unwrap();
        agent.busy = false;
        agent.inbox.clear();

        // A new message interrupts the turn; closing the app ends it.
        let _ = app.answer(id, "go");
        app.interrupt(0, id);
        assert!(!app.state.projects[0].agent(id).unwrap().stopped_by_user);
        let _ = app.after_change(0);
        assert!(app.turns.contains_key(&(0, id)));
        let _ = app.update(Message::Quit);
        assert!(app.turns.is_empty());
        assert!(!app.state.projects[0].agent(id).unwrap().stopped_by_user);
    }

    #[test]
    fn undo_waits_while_the_repo_has_tasks() {
        let (mut app, root, chief) = repo_app("tasks", model::Mode::Autopilot);
        ask_and_wait(&mut app, chief);
        let lead = added_lead(&app).unwrap();
        let repo = app.state.projects[0].repos.len() - 1;
        let mut card = demo::state().projects.remove(0).cards.remove(0);
        card.repo = repo;
        app.state.projects[0].cards.push(card);
        let _ = app.update(Message::UndoRepo(lead));
        assert_eq!(added_lead(&app), Some(lead));
        assert!(root.join("admin").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ask_me_creates_only_after_the_user_says_so() {
        let (mut app, root, chief) = repo_app("ask", model::Mode::AskMe);
        // Declined: nothing is made.
        ask_for_repo(&mut app, chief);
        assert!(!root.join("admin").exists());
        let question = open_question(&app, chief);
        let _ = app.choose(chief, question, 1);
        assert!(!root.join("admin").exists());
        assert!(added_lead(&app).is_none());
        // Typing instead of pressing the button is not a yes.
        ask_for_repo(&mut app, chief);
        let question = open_question(&app, chief);
        let _ = app.answer(chief, "wait");
        let _ = app.choose(chief, question, 0);
        assert!(!root.join("admin").exists());
        // Neither is a button pressed after Stop.
        ask_for_repo(&mut app, chief);
        let question = open_question(&app, chief);
        app.stop_by_user(0, chief);
        let _ = app.choose(chief, question, 0);
        assert!(!root.join("admin").exists());
        // Approved, once the user has written to the stopped orchestrator.
        let _ = app.answer(chief, "go on");
        ask_for_repo(&mut app, chief);
        let question = open_question(&app, chief);
        let _ = app.choose(chief, question, 0);
        pump(&mut app, |app| added_lead(app).is_some());
        assert!(root.join("admin").join("README.md").is_file());
        assert!(added_lead(&app).is_some());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A push that sends nothing and says it worked.
    fn ok_push() -> add_repo::Push {
        std::sync::Arc::new(|_, _, _| Ok(()))
    }

    type GhCalls = std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>;

    /// A `gh` that never runs anything: it logs its arguments and answers
    /// `api user` with `octo` and `repo create` with `made`.
    fn fake_gh(made: Result<String, String>) -> (add_repo::Gh, GhCalls) {
        let calls = GhCalls::default();
        let log = calls.clone();
        let gh: add_repo::Gh = std::sync::Arc::new(move |_, args| {
            log.lock().unwrap().push(args.to_vec());
            if args[0] == "api" {
                Ok("octo\n".to_owned())
            } else {
                made.clone()
            }
        });
        (gh, calls)
    }

    /// Picks up the GitHub threads' news until `done` holds.
    fn pump(app: &mut App, done: impl Fn(&App) -> bool) {
        for _ in 0..3000 {
            let _ = app.take_repo_events();
            if done(app) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("no news from the GitHub thread");
    }

    fn github_block(extra: &str) -> Vec<actions::Action> {
        let block = format!(
            "```sugento\n[{{\"do\":\"add_repo\",\"name\":\"admin\",\"why\":\"a\\u001b[2Jb {}\",\"github\":\"private\"{extra}}}]\n```",
            "x".repeat(400)
        );
        let (found, errors) = actions::parse(&block);
        assert!(errors.is_empty());
        found
    }

    fn has_card(app: &App, chief: AgentId) -> bool {
        question::pending(app.state.projects[0].agent(chief).unwrap()).is_some()
    }

    #[test]
    fn github_approval_follows_the_requesting_project_after_removal() {
        for requester in [1, 0] {
            let (mut app, root, chief) = repo_app("gh-move", model::Mode::AskMe);
            let mut other = app.state.projects[0].clone();
            other.key = other.key.wrapping_add(1);
            app.state.projects.push(other);
            let _ = app.apply_actions(requester, chief, github_block(""));
            app.state.projects.remove(0);

            // Wait for the real sender even when no card should appear.
            let event = app
                .repo_events
                .1
                .recv_timeout(std::time::Duration::from_secs(120))
                .unwrap();
            app.repo_events.0.send(event).unwrap();
            let _ = app.take_repo_events();
            assert_eq!(has_card(&app, chief), requester == 1);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn the_card_names_the_github_account_and_cleans_the_reason() {
        let (mut app, root, chief) = repo_app("gh", model::Mode::AskMe);
        let (gh, calls) = fake_gh(Ok(String::new()));
        app.gh = gh;
        app.push = ok_push();
        let _ = app.apply_actions(0, chief, github_block(""));
        pump(&mut app, |app| has_card(app, chief));
        let agent = app.state.projects[0].agent(chief).unwrap();
        let text = &question::pending(agent).unwrap().0.text;
        assert!(text.contains("This also creates a PRIVATE GitHub repo named admin under octo."));
        assert!(!text.chars().any(|c| c.is_control()));
        let Some(add_repo::RepoLine::Asked(request)) = &agent.transcript.last().unwrap().repo_line
        else {
            panic!("no card");
        };
        assert!(request.github);
        // Only the account was asked, and nothing is made before Create.
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert!(!root.join("admin").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn no_github_repo_when_the_account_cannot_be_read() {
        let (mut app, root, chief) = repo_app("gh-acct", model::Mode::AskMe);
        app.gh = std::sync::Arc::new(|_, _| Err("not logged in".to_owned()));
        app.push = ok_push();
        let _ = app.apply_actions(0, chief, github_block(""));
        pump(&mut app, |app| has_card(app, chief));
        let agent = app.state.projects[0].agent(chief).unwrap();
        assert!(
            question::pending(agent)
                .unwrap()
                .0
                .text
                .contains("account could not be read, so no GitHub repo")
        );
        let Some(add_repo::RepoLine::Asked(request)) = &agent.transcript.last().unwrap().repo_line
        else {
            panic!("no card");
        };
        assert!(!request.github);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn autopilot_publishes_privately_and_a_failure_keeps_the_local_repo() {
        for (label, made) in [
            ("ok", Ok(String::new())),
            (
                "timeout",
                Err("`gh` took longer than 30 seconds".to_owned()),
            ),
            ("refused", Err("name already exists".to_owned())),
        ] {
            let (mut app, root, chief) = repo_app(&format!("gh-{label}"), model::Mode::Autopilot);
            let (gh, calls) = fake_gh(made.clone());
            let pushes: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> =
                Default::default();
            let log = pushes.clone();
            let push: add_repo::Push = std::sync::Arc::new(move |_, owner, name| {
                log.lock()
                    .unwrap()
                    .push((owner.to_owned(), name.to_owned()));
                Ok(())
            });
            app.gh = gh;
            app.push = push;
            // Busy, so the news stays in the inbox for this test to read.
            app.state.projects[0].agent_mut(chief).unwrap().busy = true;
            let _ = app.apply_actions(0, chief, github_block(""));
            pump(&mut app, |app| added_lead(app).is_some());
            assert!(root.join("admin").join(".git").is_dir());
            pump(&mut app, |app| {
                added_lead(app).is_some() && app.github_running == 0
            });
            assert_eq!(app.github_auto, 1);
            let calls = calls.lock().unwrap();
            // The owner is read first, then the repo is made.
            assert_eq!(calls.len(), 2, "{label}");
            assert_eq!(calls[0][0], "api");
            let exact = [
                "repo",
                "create",
                "--private",
                "--source",
                ".",
                "--remote",
                "origin",
                "--",
                "admin",
            ];
            assert_eq!(calls[1], exact, "{label}");
            // The app pushes itself, to the account `gh` named, only after the
            // repo was made.
            let pushed = pushes.lock().unwrap().clone();
            if made.is_ok() {
                assert_eq!(pushed, [("octo".to_owned(), "admin".to_owned())], "{label}");
            } else {
                assert!(pushed.is_empty(), "{label}");
            }
            let agent = app.state.projects[0].agent(chief).unwrap();
            // Nobody clicked, so the chat says what was made and under whom.
            let notice = &agent.transcript.last().unwrap().text;
            if made.is_ok() {
                assert_eq!(notice, "Created the PRIVATE GitHub repo admin under octo.");
            } else {
                // gh ran, so it may have made the repo before it failed.
                assert!(notice.contains("may already exist on GitHub"), "{notice}");
            }
            let news = agent.inbox.back().unwrap();
            if made.is_ok() {
                assert!(news.contains("was made"), "{news}");
            } else {
                assert!(news.contains("GitHub may already have the repo"), "{news}");
                assert!(news.contains("not retried"), "{news}");
                assert!(added_lead(&app).is_some());
            }
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn a_publish_result_for_a_removed_project_is_saved_nowhere() {
        let (mut app, root, chief) = repo_app("gh-gone", model::Mode::Autopilot);
        let mut other = app.state.projects[0].clone();
        other.key = app.state.projects[0].key.wrapping_add(1000);
        let gone = app.state.projects[0].key;
        for project in &mut app
            .state
            .projects
            .iter_mut()
            .chain(std::iter::once(&mut other))
        {
            attach_repo(
                project,
                "admin".to_owned(),
                root.join("admin"),
                Some(String::new()),
            );
        }
        // The project is removed while its publish is in flight; another
        // project (with an `admin` lead too) now sits at its old place.
        app.state.projects = vec![other];
        app.github_running = 1;
        app.repo_events
            .0
            .send(add_repo::Event::Published {
                project: gone,
                chief,
                lead: "lead:admin".to_owned(),
                name: "admin".to_owned(),
                account: Some("octo".to_owned()),
                result: Ok(()),
            })
            .unwrap();
        let _ = app.take_repo_events();
        assert_eq!(app.github_running, 0);
        assert!(
            app.state.projects[0]
                .repos
                .iter()
                .all(|r| r.github != Some("octo/admin".to_owned()))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_folder_finished_when_the_app_closed_is_adopted_at_start() {
        let (mut app, root, _chief) = repo_app("adopt", model::Mode::Autopilot);
        let dir = store::folder().unwrap();
        let path = root.join("late");
        let project = app.state.projects[0].name.clone();
        let print = add_repo::create(&path, &project).unwrap();
        add_repo::note_pending(
            &dir,
            add_repo::Pending {
                project: app.state.projects[0].key,
                name: project,
                repo: "late".to_owned(),
                path: path.clone(),
                print: Some(print),
                run: 0,
            },
        );
        let parents = vec![(app.state.projects[0].key, root.clone())];
        let found = add_repo::recover(&dir, &parents);
        let mut state = std::mem::take(&mut app.state);
        let before = state.projects[0].repos.len();
        assert_eq!(adopt_recovered(&mut state, found.clone()), vec![0]);
        assert_eq!(state.projects[0].repos.len(), before + 1);
        assert_eq!(state.projects[0].repos.last().unwrap().path, path);
        // Settled: nothing more is found, and a repeat adds nothing.
        assert!(add_repo::recover(&dir, &parents).is_empty());
        assert!(adopt_recovered(&mut state, found).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_folder_already_adopted_is_not_added_twice() {
        let (mut app, root, chief) = repo_app("twice", model::Mode::Autopilot);
        let path = root.join("admin");
        let print = add_repo::create(&path, "P").unwrap();
        let before = app.state.projects[0].repos.len();
        attach_repo(
            &mut app.state.projects[0],
            "admin".to_owned(),
            path.clone(),
            Some(String::new()),
        );
        let made = app.repo_created(
            0,
            chief,
            &add_repo::tests::request("admin"),
            false,
            path,
            print,
        );
        assert!(made.is_err());
        assert_eq!(app.state.projects[0].repos.len(), before + 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn one_publish_ending_does_not_free_the_other() {
        let (mut app, root, chief) = repo_app("gh-two", model::Mode::Autopilot);
        app.github_running = 2;
        let done = |app: &App| {
            app.repo_events
                .0
                .send(add_repo::Event::Published {
                    project: app.state.projects[0].key,
                    chief,
                    lead: "lead:admin".to_owned(),
                    name: "admin".to_owned(),
                    account: Some("octo".to_owned()),
                    result: Ok(()),
                })
                .unwrap();
        };
        done(&app);
        let _ = app.take_repo_events();
        assert_eq!(app.github_running, 1);
        done(&app);
        let _ = app.take_repo_events();
        assert_eq!(app.github_running, 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_github_result_wakes_an_idle_orchestrator() {
        let (mut app, root, chief) = repo_app("gh-wake", model::Mode::Autopilot);
        app.repo_events
            .0
            .send(add_repo::Event::Published {
                project: app.state.projects[0].key,
                chief,
                lead: "lead:admin".to_owned(),
                name: "admin".to_owned(),
                account: Some("octo".to_owned()),
                result: Ok(()),
            })
            .unwrap();
        let _ = app.take_repo_events();
        // The news was handed to a turn that started, not left waiting.
        let agent = app.state.projects[0].agent(chief).unwrap();
        assert!(agent.busy, "the orchestrator did not start a turn");
        assert!(agent.inbox.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn autopilot_makes_no_github_repo_when_the_owner_is_unknown() {
        let (mut app, root, chief) = repo_app("gh-owner", model::Mode::Autopilot);
        let calls = GhCalls::default();
        let log = calls.clone();
        app.gh = std::sync::Arc::new(move |_, args| {
            log.lock().unwrap().push(args.to_vec());
            Err("not logged in".to_owned())
        });
        app.push = ok_push();
        let _ = app.apply_actions(0, chief, github_block(""));
        pump(&mut app, |app| {
            added_lead(app).is_some() && app.github_running == 0
        });
        // Only the owner was asked; the local repo stays.
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert!(added_lead(&app).is_some());
        let agent = app.state.projects[0].agent(chief).unwrap();
        assert!(
            agent
                .transcript
                .last()
                .unwrap()
                .text
                .contains("was not created")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn autopilot_asks_once_it_made_three_github_repos_or_one_is_running() {
        for (made, busy) in [(add_repo::MAX_AUTO_GITHUB, false), (0, true)] {
            let (mut app, root, chief) = repo_app("gh-cap", model::Mode::Autopilot);
            let (gh, calls) = fake_gh(Ok(String::new()));
            app.gh = gh;
            app.push = ok_push();
            app.github_auto = made;
            app.github_running = u8::from(busy);
            let _ = app.apply_actions(0, chief, github_block(""));
            pump(&mut app, |app| has_card(app, chief));
            assert!(!root.join("admin").exists());
            assert_eq!(calls.lock().unwrap().len(), 1);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn three_github_requests_in_one_reply_make_one_with_a_limit_of_one() {
        let (mut app, root, chief) = repo_app("gh-three", model::Mode::Autopilot);
        let (gh, _calls) = fake_gh(Ok(String::new()));
        app.gh = gh;
        app.push = ok_push();
        app.state.projects[0].agent_mut(chief).unwrap().busy = true;
        let items: Vec<String> = ["ra", "rb", "rc"]
            .iter()
            .map(|n| format!("{{\"do\":\"add_repo\",\"name\":\"{n}\",\"github\":\"private\"}}"))
            .collect();
        let block = format!("```sugento\n[{}]\n```", items.join(","));
        let (found, errors) = actions::parse(&block);
        assert!(errors.is_empty());
        let _ = app.apply_actions(0, chief, found);
        // The slot is taken at once, before any folder is ready.
        assert_eq!((app.github_running, app.github_auto), (1, 1));
        pump(&mut app, |app| app.github_running == 0);
        let made = ["ra", "rb", "rc"]
            .iter()
            .filter(|n| root.join(n).join(".git").is_dir())
            .count();
        assert_eq!(made, 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_folder_made_after_its_project_moved_lands_in_the_right_project() {
        let (mut app, root, chief) = repo_app("moved", model::Mode::Autopilot);
        app.state.projects[0].agent_mut(chief).unwrap().busy = true;
        let key = app.state.projects[0].key;
        ask_for_repo(&mut app, chief);
        // Another project in front, before the folder is taken in.
        let mut other = demo::state().projects.remove(0);
        other.key = key + 1;
        let others = other.repos.len();
        app.state.projects.insert(0, other);
        pump(&mut app, |app| {
            app.state.projects[1].resolve("lead:admin").is_some()
        });
        assert!(app.state.projects[0].resolve("lead:admin").is_none());
        assert_eq!(app.state.projects[0].repos.len(), others);
        // A project gone meanwhile: nothing lands anywhere.
        let (mut app2, root2, chief2) = repo_app("gone", model::Mode::Autopilot);
        ask_for_repo(&mut app2, chief2);
        app2.state.projects.clear();
        // Wait for the folder thread's one news (it is the thread's last act),
        // then hand it to the app: no fixed sleep, and no thread is left
        // running in the folder that is deleted below.
        let news = app2
            .repo_events
            .1
            .recv_timeout(std::time::Duration::from_secs(120))
            .expect("no news from the folder thread");
        assert!(matches!(news, add_repo::Event::Created { .. }));
        app2.repo_events.0.send(news).unwrap();
        let _ = app2.take_repo_events();
        assert!(app2.state.projects.is_empty());
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(root2);
    }

    #[test]
    fn an_unknown_github_value_is_refused() {
        let (mut app, root, chief) = repo_app("gh-bad", model::Mode::Autopilot);
        let block =
            "```sugento\n[{\"do\":\"add_repo\",\"name\":\"admin\",\"github\":\"public\"}]\n```";
        let (found, _) = actions::parse(block);
        let _ = app.apply_actions(0, chief, found);
        assert!(!root.join("admin").exists());
        assert!(added_lead(&app).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn only_the_orchestrator_adds_repos() {
        let (mut app, root, _) = repo_app("lead", model::Mode::Autopilot);
        let lead = app.state.projects[0].lead_of(0).unwrap().id;
        ask_for_repo(&mut app, lead);
        assert!(!root.join("admin").exists());
        assert!(added_lead(&app).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn data_saved_before_added_repos_still_loads() {
        let state: model::State =
            serde_json::from_str(include_str!("testdata/state-0.10.13.json")).unwrap();
        let mut entries = state.projects[0].agents.iter().flat_map(|a| &a.transcript);
        assert!(entries.all(|e| e.repo_line.is_none()));
    }

    #[test]
    fn the_demo_and_the_setup_steps_work() {
        let mut app = test_app();
        assert!(app.project().is_none());

        // The demo starts, moves by itself, and gives the real data back.
        let _ = app.update(Message::StartDemo);
        assert!(app.is_demo());
        let cards = app.project().unwrap().cards.len();
        for _ in 0..400 {
            let _ = app.update(Message::Tick);
        }
        assert!(app.project().unwrap().cards.len() > cards);
        let _ = app.update(Message::ExitDemo);
        assert!(!app.is_demo());
        assert!(app.project().is_none());

        // The setup does not let an empty repo list through.
        let _ = app.update(Message::NewProject);
        let _ = app.update(Message::FormStep(1));
        let _ = app.update(Message::FormStep(2));
        let form = app.form.as_ref().unwrap();
        assert_eq!(form.step, 1);
        assert!(form.error.is_some());

        // Picking workers by chip keeps a clean list.
        let _ = app.update(Message::FormToggleWorker("codex".to_owned()));
        let _ = app.update(Message::FormToggleWorker("claude:haiku".to_owned()));
        assert_eq!(app.form.as_ref().unwrap().workers, "claude:sonnet, codex");
    }

    #[track_caller]
    fn moves(path: &str, expected: &str) {
        let found = moved_path(Path::new("/a/repo"), Path::new("/b/new"), Path::new(path));
        assert_eq!(found, Path::new(expected));
    }

    #[test]
    fn the_old_folder_and_everything_in_it_moves() {
        moves("/a/repo", "/b/new");
        moves("/a/repo/", "/b/new");
        moves("/a/repo/web/src", "/b/new/web/src");
        let slashed = moved_path(
            Path::new("/a/repo/"),
            Path::new("/b/new"),
            Path::new("/a/repo/web/"),
        );
        assert_eq!(slashed, Path::new("/b/new/web"));
    }

    #[test]
    fn paths_outside_the_old_folder_stay() {
        moves("/a", "/a");
        moves("/c/other", "/c/other");
        moves("/a/repo2", "/a/repo2");
        moves(
            "/a/.sugento-worktrees/repo-fix",
            "/a/.sugento-worktrees/repo-fix",
        );
        moves("", "");
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_ignore_case_and_slash_direction() {
        let old = Path::new(r"C:\a\repo");
        let new = Path::new(r"D:\code\repo");
        let moved = |path: &str| moved_path(old, new, Path::new(path));
        assert_eq!(moved(r"c:\A\Repo\Web"), Path::new(r"D:\code\repo\Web"));
        assert_eq!(moved("C:/a/repo/"), new);
        assert_eq!(moved(r"C:\a\repo2"), Path::new(r"C:\a\repo2"));
    }

    /// A folder that looks like a clone of a GitHub repo.
    fn clone_of(root: &Path, folder: &str, github: &str) -> PathBuf {
        let path = root.join(folder);
        std::fs::create_dir_all(path.join(".git")).unwrap();
        let config = format!("[remote \"origin\"]\n\turl = git@github.com:{github}.git\n");
        std::fs::write(path.join(".git").join("config"), config).unwrap();
        path
    }

    #[test]
    fn a_repo_folder_changes_only_to_a_clone_of_the_same_repo() {
        let root = std::env::temp_dir().join(format!("sugento-folder-{}", std::process::id()));
        let old = clone_of(&root, "web", "acme/web");
        let new = clone_of(&root, "web-new", "Acme/Web");
        let other = clone_of(&root, "api", "acme/api");
        let mut project = demo::state().projects.remove(0);
        project.repos.truncate(1);
        project.repos[0].path = old.clone();
        for agent in &mut project.agents {
            agent.cwd = old.clone();
            agent.busy = false;
            agent.ready = true;
        }

        assert!(change_repo_folder(&mut project, 0, other).is_err());
        assert!(change_repo_folder(&mut project, 0, root.join("none")).is_err());
        let worker = project
            .agents
            .iter()
            .position(|a| matches!(a.role, Role::Worker { repo: 0, .. }))
            .unwrap();
        project.agents[worker].busy = true;
        assert!(change_repo_folder(&mut project, 0, new.clone()).is_err());
        assert_eq!(project.repos[0].path, old);

        project.agents[worker].busy = false;
        assert_eq!(change_repo_folder(&mut project, 0, new.clone()), Ok(()));
        assert_eq!(project.repos[0].path, new);
        assert!(project.agents.iter().all(|a| a.cwd == new));
        let _ = std::fs::remove_dir_all(root);
    }
}

/// The command that opens a page of GitHub the app built itself. On Windows
/// this goes through `cmd`, so it must never get an address from an agent.
fn github_command(url: &str) -> std::process::Command {
    if cfg!(windows) {
        let mut shell = std::process::Command::new("cmd");
        shell.args(["/C", "start", "", url]);
        shell
    } else {
        direct_command(url)
    }
}

/// The command that opens an address of an agent's link: the address is one
/// argument of the program and never goes through a shell.
fn link_command(url: &str) -> std::process::Command {
    if cfg!(windows) {
        let mut open = std::process::Command::new("rundll32");
        open.args(["url.dll,FileProtocolHandler", url]);
        open
    } else {
        direct_command(url)
    }
}

fn direct_command(url: &str) -> std::process::Command {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut open = std::process::Command::new(program);
    open.arg(url);
    open
}

/// The command for a click on the link of a card with this address, found by
/// the address (a list that changed since the click cannot misdirect it) and
/// checked again.
fn link_click_command(project: &Project, card: u64, url: &str) -> Option<std::process::Command> {
    let link = project
        .cards
        .iter()
        .find(|c| c.id == card)?
        .design
        .links
        .iter()
        .find(|l| l.url == url)?;
    card_design::https_url(&link.url).map(|url| link_command(&url))
}
