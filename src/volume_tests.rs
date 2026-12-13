//! How many `git` and `gh` processes the app starts with many worktrees (#388).
//!
//! The app runs headless on a made-up state: one repo with 40 worker folders
//! (merged but kept, open pull request, still working). `git` and `gh` are fast
//! stub programs that log every call and answer plausibly. The app's timer is
//! driven by hand for a simulated minute and the async work it starts really
//! runs. This runs in a child process, so the changed PATH touches no other test.
//! Nothing here uses the real data folder, a real repo, the network or the
//! desktop.

use crate::{App, Message, model};
use iced::futures::StreamExt;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const WORKERS: usize = 40;
const KEPT: usize = 12;
const OPEN: usize = 14;
/// A simulated minute, in 33 ms ticks.
const MINUTE_TICKS: u64 = 60_000 / 33;

/// Calls per simulated minute that the app may not exceed (set from the
/// measurement after the fix; see the PR).
const BUDGET_TOTAL: usize = 60;
const BUDGET_GH_PR_LIST: usize = 7;
const BUDGET_KEEP: usize = 40;

const STUB: &str = r#"
use std::io::Write;
fn main() {
    let exe = std::env::current_exe().unwrap();
    let name = exe.file_stem().unwrap().to_string_lossy().to_string();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cwd = std::env::current_dir().unwrap_or_default();
    let dir = cwd.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let line = format!("{name}\t{dir}\t{}\n", args.join(" "));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(exe.with_file_name("calls.log")) {
        let _ = f.write_all(line.as_bytes());
    }
    let mut sub = None;
    let mut rest: Vec<&str> = Vec::new();
    let mut skip = false;
    for a in &args {
        if skip { skip = false; continue; }
        if sub.is_none() {
            if a == "-c" { skip = true; continue; }
            if a.starts_with('-') { continue; }
            sub = Some(a.as_str());
        } else { rest.push(a.as_str()); }
    }
    let has = |s: &str| rest.contains(&s);
    let hex = |c: char| c.to_string().repeat(40);
    if name == "gh" {
        if sub == Some("pr") && has("list") {
            print!("{}", std::fs::read_to_string(exe.with_file_name("prs.json")).unwrap_or_default());
        }
        return;
    }
    if args.iter().any(|a| a == "--version") { println!("git version 2.45.0"); return; }
    match sub {
        Some("rev-parse") => {
            if has("--git-dir") || has("--git-common-dir") { println!(".git"); }
            else if has("--show-toplevel") { println!("{}", cwd.display()); }
            else if has("--abbrev-ref") { println!("{dir}"); }
        }
        Some("log") => {
            println!("{} commit: work", hex('c'));
            println!("{} checkout: moving from main to {dir}", hex('b'));
            println!("{} clone: from x", hex('a'));
        }
        Some("for-each-ref") => println!("{} refs/heads/{dir}", hex('d')),
        Some("worktree") => if has("list") { println!("worktree /x/repo\nHEAD {}\nbranch refs/heads/main\n", hex('e')); },
        Some("status") => if dir.starts_with("kept") { print!("? untracked.txt\0"); },
        Some("rev-list") => println!("0"),
        _ => {}
    }
}
"#;

/// The rows of the report, by what the call is for.
fn caller(line: &str) -> &'static str {
    let mut part = line.splitn(3, '\t');
    let (program, _, args) = (
        part.next().unwrap_or(""),
        part.next(),
        part.next().unwrap_or(""),
    );
    let args = args.replace("--no-pager ", "");
    if program == "gh" {
        return if args.starts_with("pr list") {
            "github poll (gh pr list)"
        } else {
            "other gh"
        };
    }
    let first = args.split_whitespace().next().unwrap_or("");
    let preamble = (first == "rev-parse"
        && (args.contains("--git-dir") || args.contains("--git-common-dir")))
        || (first == "config")
        || (first == "ls-files" && args.contains("--stage"))
        || args == "--version";
    if preamble {
        "safe_git preamble (every command)"
    } else if matches!(
        first,
        "rev-parse"
            | "log"
            | "for-each-ref"
            | "worktree"
            | "status"
            | "rev-list"
            | "ls-remote"
            | "cat-file"
    ) {
        "folder look (keep.rs)"
    } else {
        "other git"
    }
}

/// Collapses the folder names, so one pattern is one row.
fn pattern(line: &str) -> String {
    let mut part = line.splitn(3, '\t');
    let program = part.next().unwrap_or("");
    let _ = part.next();
    let args = part.next().unwrap_or("").replace("--no-pager ", "");
    let words: Vec<&str> = args.split_whitespace().take(3).collect();
    format!("{program} {}", words.join(" "))
}

struct Driver {
    rt: std::sync::Arc<tokio::runtime::Runtime>,
    tx: tokio::sync::mpsc::UnboundedSender<Message>,
    rx: tokio::sync::mpsc::UnboundedReceiver<Message>,
    pending: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Driver {
    fn new() -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Self {
            rt: std::sync::Arc::new(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build()
                    .unwrap(),
            ),
            tx,
            rx,
            pending: Default::default(),
        }
    }

    /// Starts the task's async work for real; its messages come back in `settle`.
    fn run(&self, task: iced::Task<Message>) {
        use std::sync::atomic::Ordering::SeqCst;
        let Some(mut stream) = iced_runtime::task::into_stream(task) else {
            return;
        };
        let (tx, pending) = (self.tx.clone(), self.pending.clone());
        pending.fetch_add(1, SeqCst);
        self.rt.spawn(async move {
            while let Some(action) = stream.next().await {
                if let iced_runtime::Action::Output(message) = action {
                    let _ = tx.send(message);
                }
            }
            pending.fetch_sub(1, SeqCst);
        });
    }

    /// Gives the app every message the work made, until the work is over (or
    /// `limit` has passed: some work waits for things that do not exist here).
    fn settle(&mut self, app: &mut App, limit: Duration) {
        use std::sync::atomic::Ordering::SeqCst;
        let start = std::time::Instant::now();
        loop {
            while let Ok(message) = self.rx.try_recv() {
                let task = app.update(message);
                self.run(task);
            }
            if self.pending.load(SeqCst) == 0 && self.rx.is_empty() {
                return;
            }
            if start.elapsed() > limit {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// The made-up state: the demo's chief and lead, and 40 workers with cards.
fn build(app: &mut App, repo: &Path, trees: &Path) -> String {
    let mut project = crate::demo::state().projects.remove(0);
    project.cards.clear();
    project
        .agents
        .retain(|a| matches!(a.role, model::Role::Chief | model::Role::Lead { .. }));
    project.repos.truncate(1);
    project.repos[0].path = repo.to_path_buf();
    project.repos[0].github = Some("owner/repo".to_owned());
    let mut prs = Vec::new();
    for i in 0..WORKERS {
        let kind = if i < KEPT {
            "kept"
        } else if i < KEPT + OPEN {
            "open"
        } else {
            "work"
        };
        let branch = format!("{kind}-{i}");
        let folder = trees.join(&branch);
        std::fs::create_dir_all(&folder).unwrap();
        let card_id = project.next();
        let worker_id = project.next();
        let mut worker = model::Agent::new(
            worker_id,
            format!("worker:{card_id}"),
            model::Role::Worker {
                repo: 0,
                card: card_id,
            },
            crate::demo::spec("sonnet"),
            folder.clone(),
        );
        worker.ready = true;
        let number = 1000 + i as u64;
        let mut pr = None;
        if kind != "work" {
            let state = if kind == "kept" { "MERGED" } else { "OPEN" };
            prs.push(serde_json::json!({
                "number": number, "headRefName": branch, "state": state,
                "reviewDecision": "", "mergeable": "MERGEABLE", "statusCheckRollup": []
            }));
            // The worker's answer to "kept": merged, but its folder holds work.
            if kind == "kept" {
                worker.kept = "its folder has work that is not pushed".to_owned();
                pr = Some(model::PrInfo {
                    number,
                    branch: branch.clone(),
                    state: "MERGED".to_owned(),
                    ..Default::default()
                });
            }
        }
        project.agents.push(worker);
        project.cards.push(model::Card {
            id: card_id,
            repo: 0,
            title: format!("Task {i}"),
            branch,
            worktree: folder,
            worker: worker_id,
            issue: Some(500 + i as u64),
            pr,
            kind: model::Kind::Working,
            label: String::new(),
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
            metrics: Default::default(),
            design: Default::default(),
            marks: Default::default(),
        });
    }
    app.state.projects = vec![project];
    app.state.current = Some(0);
    serde_json::to_string(&prs).unwrap()
}

/// The child: runs the minute and writes the log's counts next to the stubs.
#[test]
fn volume_minute_inner() {
    let Some(dir) = std::env::var_os("SUGENTO_VOLUME_DIR").map(PathBuf::from) else {
        return;
    };
    let mut app = crate::tests::test_app();
    let repo = dir.join("repo");
    let trees = dir.join(".sugento-worktrees");
    std::fs::create_dir_all(&repo).unwrap();
    let prs = build(&mut app, &repo, &trees);
    std::fs::write(dir.join("stubs").join("prs.json"), prs).unwrap();
    let mut driver = Driver::new();
    // The app starts blocking jobs inside `update`, so it needs the runtime.
    let rt = driver.rt.clone();
    let _entered = rt.enter();
    // The start: the app looks at GitHub once, then the timer runs.
    let task = app.update(Message::PollGithub);
    driver.run(task);
    driver.settle(&mut app, Duration::from_secs(90));
    let log = dir.join("stubs").join("calls.log");
    let _ = std::fs::remove_file(&log);
    let end = app.ticks + MINUTE_TICKS;
    while app.ticks < end {
        let task = app.update(Message::Tick);
        driver.run(task);
        driver.settle(&mut app, Duration::from_secs(5));
    }
    driver.settle(&mut app, Duration::from_secs(5));
    std::fs::write(dir.join("minute-done"), "ok").unwrap();
}

fn report(log: &str) -> (BTreeMap<String, BTreeMap<String, usize>>, usize) {
    let mut by_caller: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut total = 0;
    for line in log.lines() {
        total += 1;
        *by_caller
            .entry(caller(line).to_owned())
            .or_default()
            .entry(pattern(line))
            .or_default() += 1;
    }
    (by_caller, total)
}

/// Runs the minute in a child process whose PATH holds only the stubs.
fn measure() -> (BTreeMap<String, BTreeMap<String, usize>>, usize) {
    let dir = std::env::temp_dir().join(format!("sugento-volume-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let stubs = dir.join("stubs");
    std::fs::create_dir_all(&stubs).unwrap();
    std::fs::write(dir.join("stub.rs"), STUB).unwrap();
    let ext = if cfg!(windows) { ".exe" } else { "" };
    let git = stubs.join(format!("git{ext}"));
    let status = std::process::Command::new("rustc")
        .args(["-O", "--edition", "2021", "-o"])
        .arg(&git)
        .arg(dir.join("stub.rs"))
        .status()
        .expect("rustc");
    assert!(status.success());
    std::fs::copy(&git, stubs.join(format!("gh{ext}"))).unwrap();
    // Only the stubs and the system folders: no real git, gh or claude.
    let system = std::env::var_os("SystemRoot")
        .map(|root| Path::new(&root).join("System32"))
        .unwrap_or_else(|| PathBuf::from("/usr/bin"));
    let path = std::env::join_paths([stubs.clone(), system]).unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "volume_tests::volume_minute_inner",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("PATH", path)
        .env("SUGENTO_VOLUME_DIR", &dir)
        .output()
        .unwrap();
    assert!(
        dir.join("minute-done").exists(),
        "the child failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let log = std::fs::read_to_string(stubs.join("calls.log")).unwrap_or_default();
    let measured = report(&log);
    // Our own temp folder only.
    let canonical = dir.canonicalize().unwrap();
    assert!(canonical.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    println!("removing {}", canonical.display());
    let _ = std::fs::remove_dir_all(&canonical);
    measured
}

fn table(by_caller: &BTreeMap<String, BTreeMap<String, usize>>, total: usize) -> String {
    let mut text = format!("calls in one simulated minute: {total}\n");
    for (caller, patterns) in by_caller {
        let sum: usize = patterns.values().sum();
        text += &format!("{sum:>6}  {caller}\n");
        for (pattern, n) in patterns {
            text += &format!("          {n:>5}  {pattern}\n");
        }
    }
    text
}

/// The guard: fails when one simulated minute with 40 worktrees starts more
/// processes than the budget.
#[test]
fn forty_worktrees_stay_within_the_call_budget() {
    let (by_caller, total) = measure();
    let text = table(&by_caller, total);
    println!("{text}");
    let of = |name: &str| -> usize {
        by_caller
            .get(name)
            .map_or(0, |patterns| patterns.values().sum())
    };
    assert!(total <= BUDGET_TOTAL, "too many calls:\n{text}");
    assert!(
        of("github poll (gh pr list)") <= BUDGET_GH_PR_LIST,
        "too many gh pr list:\n{text}"
    );
    assert!(
        of("folder look (keep.rs)") <= BUDGET_KEEP,
        "too many folder looks:\n{text}"
    );
}

/// A `gh pr list` that never answers must not stop a repo's polling for
/// ever, and a poll asked for while the gate is shut runs once it opens.
#[test]
fn a_lost_poll_is_released_and_a_held_one_runs_later() {
    let mut app = crate::tests::test_app();
    let mut project = crate::demo::state().projects.remove(0);
    project.repos.truncate(1);
    project.repos[0].path = std::env::temp_dir().join("sugento-no-such-repo");
    app.state.projects = vec![project];
    app.ticks = 100;
    let gate = |app: &App| *app.poll_gate.lock().unwrap().get(&(0, 0)).unwrap();
    let _ = app.poll_repo(0, 0);
    assert_eq!(gate(&app), (100, true, false));
    // Asked again at once: held, and marked as wanted.
    let _ = app.poll_repo(0, 0);
    assert_eq!(gate(&app), (100, true, true));
    // The answer never comes; after a while the flag counts as lost.
    app.ticks = 100 + crate::POLL_LOST + 1;
    let _ = app.poll_repo(0, 0);
    assert_eq!(gate(&app), (app.ticks, true, false));
    // The held poll runs from the timer once the gap has passed.
    let _ = app.poll_repo(0, 0);
    app.poll_done(0, 0);
    app.ticks += crate::POLL_GAP;
    let _ = app.poll_wanted();
    assert_eq!(gate(&app), (app.ticks, true, false));
}
