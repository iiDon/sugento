//! Test-only start switch, compiled into debug (Sugento-dev) builds only:
//! `sugento --check-worktree <repo>` runs the app's real worktree add and
//! keep check on a repo folder, with no agent, prints the result and exits.
//! It uses a temp data folder, never the real one.

use std::path::PathBuf;

/// Every test-only switch is listed here and nowhere else. `run` puts the data
/// folder under the guard before it calls any of them, so a new switch cannot
/// skip it: it must pass its own folder to `store::use_explicit_test_folder`,
/// or `store::folder()` panics.
type Handler = fn(&[String]) -> Option<i32>;

const SWITCHES: &[(&str, Handler)] = &[
    ("--check-worktree", check_worktree),
    ("--crash-probe", crash_probe),
    ("--guard-probe", guard_probe),
    ("--mail-once", mail_once),
];

/// Returns the exit code when a switch was given (and has been handled).
pub fn run(args: &[String]) -> Option<i32> {
    let (_, handler) = SWITCHES
        .iter()
        .find(|(name, _)| args.iter().any(|a| a == name))?;
    crate::store::enter_test_only_switch();
    handler(args)
}

/// `sugento --crash-probe <kind> <folder>`: sets up the crash
/// records in the given folder, then crashes on purpose (see tests/crash_probe.rs).
/// On Windows `abort` is a fast fail, which no handler in the app sees.
/// `copy` exercises the real `--demo` startup path without opening a window.
fn crash_probe(args: &[String]) -> Option<i32> {
    let at = args.iter().position(|a| a == "--crash-probe")?;
    let (Some(kind), Some(home)) = (args.get(at + 1), args.get(at + 2)) else {
        return Some(2);
    };
    if !matches!(
        kind.as_str(),
        "access" | "abort" | "handover" | "handover-copy" | "copy"
    ) {
        return Some(2);
    }
    crate::store::use_explicit_test_folder(std::path::Path::new(home));
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
        };
        use windows_sys::Win32::System::ErrorReporting::{WER_FAULT_REPORTING_NO_UI, WerSetFlags};

        // Suppress both hard-error and WER dialogs, even under a GUI parent.
        // Don't raise a deliberate fault if we couldn't disable reporting UI.
        let quiet = unsafe { GetErrorMode() } | SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX;
        unsafe {
            SetErrorMode(quiet);
            // A fresh process can have no WER state (WerGetFlags returns
            // ERROR_NOT_FOUND). Set the probe's own flags directly.
            let result = WerSetFlags(WER_FAULT_REPORTING_NO_UI);
            if result < 0 {
                eprintln!("WerSetFlags failed: {result:#x}");
                return Some(2);
            }
        }
        if matches!(kind.as_str(), "copy" | "handover-copy") {
            if !matches!(crate::lock_and_record(crate::store::folder()), Ok(None)) {
                return Some(2);
            }
        } else {
            crate::crash::install(true);
            // The owner enables WER for real crashes. Undo that for this probe.
            unsafe { SetErrorMode(quiet) };
        }
        if unsafe { GetErrorMode() } != quiet {
            return Some(2);
        }
    }
    #[cfg(unix)]
    crate::crash_unix::install();
    match kind.as_str() {
        // Let the test rename its private exe while both images are mapped.
        #[cfg(windows)]
        "handover" | "handover-copy" => {
            let dir = std::path::Path::new(home);
            if std::fs::write(dir.join("ready"), "ready").is_err() {
                return Some(1);
            }
            for _ in 0..300 {
                if dir.join("renamed").exists() {
                    return Some(if crate::crash::stop_watcher() { 0 } else { 1 });
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            return Some(1);
        }
        // Ask the OS to deliver a fault instead of dereferencing an invalid
        // Rust pointer (undefined even with write_volatile).
        #[cfg(windows)]
        "access" | "copy" => unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::RaiseException(
                0xC0000005,
                1,
                2,
                [1usize, 16].as_ptr(), // write at address 16
            );
        },
        #[cfg(unix)]
        "access" => unsafe {
            libc::raise(libc::SIGILL);
        },
        "abort" => std::process::abort(),
        _ => return Some(2),
    }
    Some(0)
}

/// Test helper for the guard: a switch that forgets to pass its own folder and
/// reads the data folder. It must panic, never return a folder.
fn guard_probe(_args: &[String]) -> Option<i32> {
    let _ = crate::store::folder();
    Some(0)
}

/// 0 only when the add and the keep check both worked.
fn check_worktree(args: &[String]) -> Option<i32> {
    let at = args.iter().position(|a| a == "--check-worktree")?;
    let Some(repo) = args.get(at + 1).map(PathBuf::from) else {
        println!("check-worktree: error: give a repo folder");
        return Some(2);
    };
    let home = std::env::temp_dir().join(format!("sugento-check-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&home);
    // The folder is passed in, not read from the environment.
    crate::store::use_explicit_test_folder(&home);
    let worktree = home.join("worktree");
    // A name of its own, so a branch of the user is never touched. The test
    // sets SUGENTO_CHECK_BRANCH to make a clash.
    let branch = std::env::var("SUGENTO_CHECK_BRANCH").unwrap_or_else(|_| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        format!("sugento-check-{}-{nanos}", std::process::id())
    });
    let git = |args: &[&str]| crate::safe_git::command(&repo).args(args).output();
    let exists = |name: &str| {
        git(&["rev-parse", "--verify", "-q", &format!("refs/heads/{name}")])
            .is_ok_and(|out| out.status.success())
    };
    if exists(&branch) {
        println!("check-worktree: error: branch {branch} already exists");
        let _ = std::fs::remove_dir_all(&home);
        return Some(2);
    }
    let added = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|rt| {
            rt.block_on(crate::github::add_worktree(
                repo.clone(),
                worktree.clone(),
                branch.clone(),
                Default::default(),
                None,
            ))
        });
    let mut code = 0;
    match added {
        Ok(()) => println!("check-worktree: add ok"),
        Err(error) => {
            println!(
                "check-worktree: error: add failed: {}",
                error.replace('\n', " ")
            );
            code = 1;
        }
    }
    if code == 0 {
        // No other cards and no pull request list: there is no board and no
        // network here. Everything else is the call the app makes.
        let (work, other) = crate::keep::look(&worktree, &branch, &[], &[]);
        println!("check-worktree: keep {work:?} other_pr {other:?}");
        if work == crate::keep::Work::Unknown {
            println!("check-worktree: error: keep check could not tell");
            code = 1;
        }
    }
    // Leave no worktree entry or branch in the repo. The branch is ours: it
    // did not exist when this run started.
    let mut failed = Vec::new();
    let mut step = |what: &str, args: &[&str]| {
        if !git(args).is_ok_and(|out| out.status.success()) {
            failed.push(what.to_owned());
        }
    };
    if worktree.exists() {
        step(
            "worktree remove",
            &["worktree", "remove", "--force", &worktree.to_string_lossy()],
        );
    }
    step("worktree prune", &["worktree", "prune"]);
    if exists(&branch) {
        step("branch delete", &["branch", "-D", &branch]);
    }
    if std::fs::remove_dir_all(&home).is_err() && home.exists() {
        failed.push("temp folder remove".to_owned());
    }
    if !failed.is_empty() {
        println!(
            "check-worktree: error: cleanup failed: {}",
            failed.join(", ")
        );
        code = 1;
    }
    Some(code)
}

/// `sugento --mail-once <write|read> <tell|mail> <folder>`: a headless check
/// for a hard kill. `write` saves one tell (or one mail) the way the app does
/// when a message arrives, prints `stored` and then waits to be killed. `read`
/// is the next start: it loads the folder, finishes what was cut off, saves
/// and prints how often the message is there. The folder must be one made for
/// the test; the real data folder is refused. No agent program is started: the
/// turns the app plans are dropped, and the search path is emptied.
#[cfg(debug_assertions)]
fn mail_once(args: &[String]) -> Option<i32> {
    use crate::runner::RunEvent;
    use crate::{App, Message};
    let at = args.iter().position(|a| a == "--mail-once")?;
    let (Some(phase), Some(kind), Some(home)) = (
        args.get(at + 1),
        args.get(at + 2),
        args.get(at + 3).map(PathBuf::from),
    ) else {
        println!("mail-once: error: give write-stored|write-applied|read, tell|mail and a folder");
        return Some(2);
    };
    let home = match checked_folder(&home) {
        Ok(home) => home,
        Err(why) => {
            println!("mail-once: error: {why}");
            return Some(2);
        }
    };
    // The folder is passed in, never read from the environment.
    crate::store::use_explicit_test_folder(&home);
    // SAFETY: single-threaded start-up, before anything reads it.
    unsafe { std::env::set_var("PATH", home.join("no-programs")) };
    if crate::store::folder().as_deref() != Some(home.as_path()) {
        println!("mail-once: error: the data folder is not the test folder");
        return Some(2);
    }
    let mut app = App::boot().0;
    // `tell`: a lead tells the orchestrator. `mail`: the orchestrator tells the
    // lead. Both go through the sender's outbox, like every action.
    let tell = kind == "tell";
    let marker = "once-marker";
    if phase.starts_with("write") {
        let mut project = crate::demo::state().projects.remove(0);
        for agent in &mut project.agents {
            agent.busy = false;
            agent.inbox.clear();
            agent.cwd = Default::default();
        }
        let lead = project.lead_of(0)?.id;
        let chief = project.chief()?.id;
        let (from, to) = if tell { (lead, chief) } else { (chief, lead) };
        let to_name = project.agent(to)?.name.clone();
        app.state.projects = vec![project];
        app.state.current = Some(0);
        app.state.projects[0].deliver(from, "user", "go");
        let _ = app.after_change(0);
        let number = app.turns[&(0, from)].number;
        let block = format!(
            "```sugento\n[{{\"do\":\"tell\",\"to\":\"{to_name}\",\"text\":\"{marker}\"}}]\n```"
        );
        // The block is read: the action is saved, not yet carried out.
        let _ = app.update(Message::Run(0, from, number, RunEvent::Text(block)));
        if phase == "write-applied" {
            // The turn ends: the action is carried out and cleared in one save.
            let _ = app.update(Message::Run(
                0,
                from,
                number,
                RunEvent::Finished { error: None },
            ));
        }
        // Saves are written on their own thread (#525): wait for them.
        crate::store::finish();
        // What the file holds now: actions still waiting, and chats that have
        // the message. The two kill points must show different states.
        let saved = std::fs::read_to_string(home.join("state.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
        let agents = saved
            .as_ref()
            .and_then(|v| v["projects"][0]["agents"].as_array().cloned())
            .unwrap_or_default();
        let pending: usize = agents
            .iter()
            .map(|a| a["outbox"]["pending"].as_array().map_or(0, Vec::len))
            .sum();
        let delivered: usize = agents
            .iter()
            .flat_map(|a| a["transcript"].as_array().into_iter().flatten())
            .filter(|e| e["text"] == marker)
            .count();
        println!("stored pending={pending} delivered={delivered}");
        use std::io::Write;
        let _ = std::io::stdout().flush();
        // Waits for the hard kill.
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
    let _ = app.restart_cut_turns();
    let _ = app.after_change(0);
    let receiver_id = {
        let project = &app.state.projects[0];
        if tell {
            project.chief()?.id
        } else {
            project.lead_of(0)?.id
        }
    };
    let count = |app: &App| {
        let receiver = app.state.projects[0].agent(receiver_id).unwrap();
        let entries = receiver
            .transcript
            .iter()
            .filter(|e| e.text == marker)
            .count();
        let unsent = receiver.unsent.iter().flat_map(|(_, mail)| mail);
        let waiting = receiver.inbox.iter().chain(unsent);
        (entries, waiting.filter(|m| m.ends_with(marker)).count())
    };
    // The fake agent: if a turn was planned for the receiver, its prompt holds
    // `unsent`; the tool answers at once, so the prompt is handed over.
    let (_, in_prompt) = count(&app);
    let mut handed = 0;
    if let Some(turn) = app.turns.get(&(0, receiver_id)) {
        let number = turn.number;
        let held = app.state.projects[0]
            .agent(receiver_id)
            .unwrap()
            .unsent
            .clone();
        handed = held
            .iter()
            .flat_map(|(_, mail)| mail)
            .filter(|m| m.ends_with(marker))
            .count();
        let _ = app.update(Message::Run(
            0,
            receiver_id,
            number,
            RunEvent::Session("fake".to_owned()),
        ));
    }
    let (entries, queued) = count(&app);
    println!("seen entries={entries} in_prompt={in_prompt} handed={handed} queued={queued}");
    Some(0)
}

/// The folder to use, as its real path: a direct child of the real temp folder,
/// named with the test prefix, not a link, and not one of the app's own data
/// folders. Checked before anything is made or written there.
#[cfg(debug_assertions)]
fn checked_folder(home: &std::path::Path) -> Result<PathBuf, String> {
    let name = home
        .file_name()
        .filter(|n| n.to_string_lossy().starts_with("sugento-mail-once"))
        .ok_or("the folder name must start with sugento-mail-once")?;
    let parent = home.parent().ok_or("the folder has no parent")?;
    let parent = std::fs::canonicalize(parent).map_err(|e| format!("parent: {e}"))?;
    let temp = std::fs::canonicalize(std::env::temp_dir()).map_err(|e| format!("temp: {e}"))?;
    if parent != temp {
        return Err("the folder must be directly in the temp folder".into());
    }
    let wanted = parent.join(name);
    // A link or junction: it may point at a real folder.
    if let Ok(meta) = std::fs::symlink_metadata(&wanted) {
        let linked = meta.file_type().is_symlink()
            || std::fs::canonicalize(&wanted).ok().as_deref() != Some(wanted.as_path());
        if linked {
            return Err("the folder is a link".into());
        }
    }
    // The app's own data folders, found without SUGENTO_HOME.
    let own = dirs::config_dir()
        .into_iter()
        .flat_map(|config| ["Sugento", "Sugento-dev"].map(|name| config.join(name)));
    for real in own {
        if std::fs::canonicalize(&real).is_ok_and(|real| real == wanted) || real == wanted {
            return Err("that is the app's real data folder".into());
        }
    }
    std::fs::create_dir_all(&wanted).map_err(|e| format!("create: {e}"))?;
    // Again after it exists: it must still be itself.
    match std::fs::canonicalize(&wanted) {
        Ok(now) if now == wanted => Ok(wanted),
        _ => Err("the folder resolves somewhere else".into()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_test_only_switch_goes_through_the_guard() {
        let names: Vec<&str> = super::SWITCHES.iter().map(|(name, _)| *name).collect();
        for name in [
            "--check-worktree",
            "--crash-probe",
            "--mail-once",
            "--guard-probe",
        ] {
            assert!(names.contains(&name), "{name} is not in SWITCHES");
        }
    }
}
