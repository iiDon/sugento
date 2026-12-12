//! Test-only start switch, compiled into debug (Sugento-dev) builds only:
//! `sugento --check-worktree <repo>` runs the app's real worktree add and
//! keep check on a repo folder, with no agent, prints the result and exits.
//! It uses a temp data folder, never the real one.

use std::path::PathBuf;

/// Returns the exit code when the switch was given (and has been handled).
/// 0 only when the add and the keep check both worked.
pub fn run(args: &[String]) -> Option<i32> {
    let at = args.iter().position(|a| a == "--check-worktree")?;
    let Some(repo) = args.get(at + 1).map(PathBuf::from) else {
        println!("check-worktree: error: give a repo folder");
        return Some(2);
    };
    let home = std::env::temp_dir().join(format!("sugento-check-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&home);
    // SAFETY: single-threaded start-up, before anything reads it.
    unsafe { std::env::set_var("SUGENTO_HOME", &home) };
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
pub fn mail_once(args: &[String]) -> Option<i32> {
    use crate::runner::RunEvent;
    use crate::{App, Message};
    let at = args.iter().position(|a| a == "--mail-once")?;
    let (Some(phase), Some(kind), Some(home)) = (
        args.get(at + 1),
        args.get(at + 2),
        args.get(at + 3).map(PathBuf::from),
    ) else {
        println!("mail-once: error: give write|read, tell|mail and a folder");
        return Some(2);
    };
    if !home.to_string_lossy().contains("sugento-mail-once")
        || !home.starts_with(std::env::temp_dir())
    {
        println!("mail-once: error: the folder must be a temp folder named sugento-mail-once*");
        return Some(2);
    }
    let _ = std::fs::create_dir_all(&home);
    // SAFETY: single-threaded start-up, before anything reads them.
    unsafe {
        std::env::set_var("SUGENTO_HOME", &home);
        std::env::set_var("PATH", home.join("no-programs"));
    }
    let mut app = App::boot().0;
    let tell = kind == "tell";
    if phase == "write" {
        let mut project = crate::demo::state().projects.remove(0);
        for agent in &mut project.agents {
            agent.busy = false;
            agent.inbox.clear();
            agent.cwd = Default::default();
        }
        let lead = project.lead_of(0)?.id;
        app.state.projects = vec![project];
        app.state.current = Some(0);
        app.state.projects[0].deliver(lead, "user", "go");
        let _ = app.after_change(0);
        if tell {
            let number = app.turns[&(0, lead)].number;
            let block =
                "```sugento\n[{\"do\":\"tell\",\"to\":\"chief\",\"text\":\"once-marker\"}]\n```";
            let _ = app.update(Message::Run(
                0,
                lead,
                number,
                RunEvent::Text(block.to_owned()),
            ));
        } else {
            app.state.projects[0].deliver(lead, "chief", "once-marker");
            let _ = app.after_change(0);
        }
        println!("stored");
        use std::io::Write;
        let _ = std::io::stdout().flush();
        // Waits for the hard kill.
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
    let _ = app.recover();
    let _ = app.after_change(0);
    let project = &app.state.projects[0];
    let seen = |id: u64| {
        let agent = project.agent(id).unwrap();
        let entries = agent
            .transcript
            .iter()
            .filter(|e| e.text == "once-marker")
            .count();
        let unsent = agent.unsent.iter().flat_map(|(_, mail)| mail);
        let waiting = agent.inbox.iter().chain(unsent);
        let queued = waiting.filter(|m| m.ends_with("once-marker")).count();
        (entries, queued)
    };
    let (who, (entries, queued)) = match tell {
        true => ("chief", seen(project.chief()?.id)),
        false => ("lead", seen(project.lead_of(0)?.id)),
    };
    println!("seen {who} entries={entries} queued={queued}");
    Some(0)
}
