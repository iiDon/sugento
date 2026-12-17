use super::*;
use std::fs;
use std::sync::Mutex;

/// The seed build is one at a time in the whole app, so tests that build
/// take turns.
static TURN: Mutex<()> = Mutex::new(());

fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

/// A folder under the system temp folder, deleted when the test ends. Every
/// test works only in its own; none touches the real data folder.
struct Temp(PathBuf);

impl Temp {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("sugento-mseed-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        // Git cannot use the `\\?\` form that Windows gives for a canonical path.
        let real = path.canonicalize().unwrap();
        let text = real.to_string_lossy().into_owned();
        Temp(PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text)))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = crate::safe_git::plain_for_tests(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// `root/repo` (a Rust repo with one commit that is also `origin/main`),
/// `root/.sugento-worktrees`, and `root/data/seeds`.
fn layout(label: &str) -> (Temp, PathBuf, PathBuf) {
    let temp = Temp::new(label);
    let repo = temp.0.join("repo");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(temp.0.join(".sugento-worktrees")).unwrap();
    let seeds = temp.0.join("data/seeds");
    fs::create_dir_all(&seeds).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    fs::write(repo.join("Cargo.lock"), "lock one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    (temp, repo, seeds)
}

fn commit_more(repo: &Path, n: usize, lock: &str) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    for _ in 0..n {
        let i = NEXT.fetch_add(1, Ordering::Relaxed);
        fs::write(repo.join(format!("f{i}.txt")), format!("{i}")).unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-q", "-m", &format!("more {i}")]);
    }
    fs::write(repo.join("Cargo.lock"), lock).unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", "lock"]);
    git(repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
}

fn plenty(_: &Path) -> Option<u64> {
    Some(u64::MAX / 2)
}
fn little(_: &Path) -> Option<u64> {
    Some(100)
}
fn yes(_: &Path) -> bool {
    true
}
fn plugged() -> bool {
    false
}
fn unplugged() -> bool {
    true
}
fn clock() -> u64 {
    5_000_000
}

fn machine() -> Machine {
    Machine {
        free_bytes: plenty,
        margin: 0,
        on_battery: plugged,
        now: clock,
        allowed: yes,
    }
}

/// A build that only writes a file into `target`.
fn fake(cwd: &Path, _: &[Vec<String>], _: &AtomicBool) -> Result<(), String> {
    fs::create_dir_all(cwd.join("target")).unwrap();
    fs::write(cwd.join("target/built.txt"), "built").unwrap();
    Ok(())
}

fn broken(_: &Path, _: &[Vec<String>], _: &AtomicBool) -> Result<(), String> {
    Err("boom".to_owned())
}

fn go(repo: &Path, seeds: &Path, m: &Machine, build: Build) -> Report {
    refresh(repo, seeds, &[], m, build, &AtomicBool::new(false))
}

// ---- consent -----------------------------------------------------------

#[test]
fn the_consent_box_shows_the_command_the_folder_and_the_disk_and_makes_nothing() {
    let (_t, repo, seeds) = layout("consent");
    let fresh = seeds.join("fresh");
    let shown = consent(&repo, &fresh).unwrap();
    assert_eq!(shown.command, "cargo build && cargo test --no-run");
    assert_eq!(shown.folder, seed_folder(&fresh, &repo));
    let text = shown.text();
    assert!(
        text.contains("cargo build && cargo test --no-run"),
        "{text}"
    );
    assert!(
        text.contains(&shown.folder.join("current").display().to_string()),
        "{text}"
    );
    assert!(text.contains("Expected disk"), "{text}");
    assert!(text.contains("battery"), "{text}");
    // Asking made no folder and ran nothing.
    assert!(!fresh.exists());
    // A repo with no known build command has nothing to allow.
    let other = repo.parent().unwrap().join("plain");
    fs::create_dir_all(&other).unwrap();
    assert!(consent(&other, &seeds).is_none());
}

#[test]
fn a_repo_is_off_until_it_was_allowed() {
    let repo = crate::model::Repo {
        name: "r".into(),
        path: PathBuf::from("r"),
        max_workers: 0,
        mcp_approved: None,
        claude_approved: Default::default(),
        github: None,
        seed_folders: Vec::new(),
        seed_off: false,
        seed_from_workers: false,
        managed_seed: false,
    };
    assert!(!crate::seed::Job::for_repo(&repo, true).managed);
    let on = crate::model::Repo {
        managed_seed: true,
        ..repo
    };
    assert!(crate::seed::Job::for_repo(&on, true).managed);
}

#[test]
fn the_app_really_uses_the_test_data_folder() {
    let own = Temp::new("own-data");
    crate::store::TEST_FOLDER.with(|f| {
        *f.borrow_mut() = Some(crate::store::TestFolder(own.0.join("data")));
    });
    let root = root().unwrap();
    assert!(root.starts_with(&own.0), "{root:?}");
    assert!(!root.to_string_lossy().contains("Sugento"));
    crate::store::TEST_FOLDER.with(|f| {
        if let Some(t) = f.borrow_mut().take() {
            std::mem::forget(t);
        }
    });
}

// ---- refresh rule ------------------------------------------------------

#[test]
fn the_refresh_rule() {
    let m = Marker {
        commit: "a".into(),
        lock: "L".into(),
        finished: 1,
        bytes: 1,
    };
    let long_ago = Attempt { at: 0, ok: true };
    let now = 10_000;
    assert_eq!(due(None, None, now, 0, ""), Some(Why::First));
    assert_eq!(due(Some(&m), None, now, 0, "L"), None);
    assert_eq!(due(Some(&m), None, now, MIN_COMMITS, "L"), None);
    assert_eq!(
        due(Some(&m), None, now, MIN_COMMITS + 1, "L"),
        Some(Why::Moved(21))
    );
    assert_eq!(due(Some(&m), None, now, 0, "other"), Some(Why::Lockfile));
    assert_eq!(
        due(Some(&m), Some(&long_ago), now, 99, "L"),
        Some(Why::Moved(99))
    );
    // At most once an hour, whatever the reason, also after a failure.
    let recent = Attempt {
        at: now - 10,
        ok: false,
    };
    assert_eq!(due(None, Some(&recent), now, 0, ""), None);
    assert_eq!(due(Some(&m), Some(&recent), now, 99, "other"), None);
    let edge = Attempt {
        at: now - MIN_GAP,
        ok: false,
    };
    assert_eq!(
        due(Some(&m), Some(&edge), now, 99, "L"),
        Some(Why::Moved(99))
    );
}

// ---- build, marker, swap -----------------------------------------------

#[test]
fn a_good_build_writes_the_marker_last_and_the_seed_is_then_a_source() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("build");
    // Hooks of the repo must not run for the checkout.
    let hooks = repo.join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    for hook in ["post-checkout", "post-commit", "post-merge", "post-rewrite"] {
        fs::write(
            hooks.join(hook),
            "#!/bin/sh\necho ran > \"$(dirname \"$0\")/../hook-ran\"\n",
        )
        .unwrap();
    }
    assert!(finished_source(&repo, &seeds, &[]).is_none());
    let report = go(&repo, &seeds, &machine(), &fake);
    assert!(matches!(report, Report::Built(_)), "{report:?}");
    let folder = seed_folder(&seeds, &repo);
    let (current, marker) = finished_source(&repo, &seeds, &[]).unwrap();
    assert_eq!(current, folder.join("current"));
    assert_eq!(marker.commit, git(&repo, &["rev-parse", "HEAD"]));
    assert!(current.join("target/built.txt").is_file());
    assert!(current.join("Cargo.toml").is_file());
    assert!(!folder.join("next").exists());
    assert!(!repo.join(".git/hook-ran").exists(), "a repo hook ran");
    // Detached: the seed does not hold a branch.
    assert_eq!(
        git(&current, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "HEAD"
    );
    // Not due again at once.
    assert_eq!(go(&repo, &seeds, &machine(), &fake), Report::NotDue);
}

#[test]
fn a_seed_with_no_marker_is_never_a_source() {
    let (_t, repo, seeds) = layout("no-marker");
    let folder = seed_folder(&seeds, &repo);
    fs::create_dir_all(folder.join("current/target")).unwrap();
    fs::write(folder.join("current/target/a"), "a").unwrap();
    assert!(finished_source(&repo, &seeds, &[]).is_none());
    // An unreadable marker is no marker.
    fs::write(folder.join("finished.json"), "{not json").unwrap();
    assert!(finished_source(&repo, &seeds, &[]).is_none());
    fs::write(
        folder.join("finished.json"),
        r#"{"commit":"","lock":"","finished":1,"bytes":1}"#,
    )
    .unwrap();
    assert!(finished_source(&repo, &seeds, &[]).is_none());
}

#[test]
fn a_failed_build_keeps_the_old_seed_logs_one_line_and_does_not_loop() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("failed");
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    let old = finished_source(&repo, &seeds, &[]).unwrap().1;
    // Main moves a lot and the lockfile changes; an hour later it is due.
    commit_more(&repo, 1, "lock two\n");
    fn later() -> u64 {
        5_000_000 + MIN_GAP + 1
    }
    let m = Machine {
        now: later,
        ..machine()
    };
    let report = go(&repo, &seeds, &m, &broken);
    match &report {
        Report::Failed(line) => assert!(
            line.contains("old seed kept") && line.contains("boom"),
            "{line}"
        ),
        other => panic!("{other:?}"),
    }
    let (current, marker) = finished_source(&repo, &seeds, &[]).unwrap();
    assert_eq!(marker, old);
    assert!(current.join("target/built.txt").is_file());
    assert!(!seed_folder(&seeds, &repo).join("next").exists());
    // No retry loop: the same moment asks nothing more.
    assert_eq!(go(&repo, &seeds, &m, &broken), Report::NotDue);
    // After the gap a good build replaces the old seed.
    fn much_later() -> u64 {
        5_000_000 + 2 * MIN_GAP + 5
    }
    let m = Machine {
        now: much_later,
        ..machine()
    };
    assert!(matches!(go(&repo, &seeds, &m, &fake), Report::Built(_)));
    let new = finished_source(&repo, &seeds, &[]).unwrap().1;
    assert_ne!(new.commit, old.commit);
    assert_ne!(new.lock, old.lock);
}

#[test]
fn main_moving_a_little_does_not_rebuild_but_a_lot_does() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("moved");
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    fn later() -> u64 {
        5_000_000 + MIN_GAP + 1
    }
    let m = Machine {
        now: later,
        ..machine()
    };
    commit_more(&repo, 3, "lock one\n");
    assert_eq!(go(&repo, &seeds, &m, &fake), Report::NotDue);
    commit_more(&repo, 20, "lock one\n");
    assert!(matches!(go(&repo, &seeds, &m, &fake), Report::Built(_)));
}

#[test]
fn battery_a_full_disk_and_a_second_build_each_skip() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("gates");
    let m = Machine {
        on_battery: unplugged,
        ..machine()
    };
    match go(&repo, &seeds, &m, &fake) {
        Report::Skipped(line) => assert!(line.contains("battery"), "{line}"),
        other => panic!("{other:?}"),
    }
    let m = Machine {
        free_bytes: little,
        margin: 1000,
        ..machine()
    };
    match go(&repo, &seeds, &m, &fake) {
        Report::Skipped(line) => assert!(line.contains("disk"), "{line}"),
        other => panic!("{other:?}"),
    }
    // Nothing ran, so nothing is finished and no attempt is on record.
    assert!(finished_source(&repo, &seeds, &[]).is_none());
    assert!(!seed_folder(&seeds, &repo).join("attempt.json").exists());
    let held = OneAtATime::take().unwrap();
    match go(&repo, &seeds, &machine(), &fake) {
        Report::Skipped(line) => assert!(line.contains("another seed build"), "{line}"),
        other => panic!("{other:?}"),
    }
    drop(held);
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
}

#[test]
fn turning_it_off_deletes_only_this_repos_seed() {
    let _turn = turn();
    let (t, repo, seeds) = layout("cleanup");
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    let beside = seeds.join("another-repo-000000");
    fs::create_dir_all(&beside).unwrap();
    fs::write(beside.join("keep.txt"), "k").unwrap();
    let outside = t.0.join("data/keep-too.txt");
    fs::write(&outside, "k").unwrap();
    delete(&repo, &seeds);
    assert!(!seed_folder(&seeds, &repo).exists());
    assert!(finished_source(&repo, &seeds, &[]).is_none());
    assert!(beside.join("keep.txt").is_file());
    assert!(outside.is_file());
    // Git forgot the seed's worktree too.
    assert!(!git(&repo, &["worktree", "list", "--porcelain"]).contains("current"));
    // Deleting again, or a repo that never had one, is quiet.
    delete(&repo, &seeds);
}

// ---- a worker folder is never the seed, by no path trick ---------------

fn link(link: &Path, to: &Path) -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(to)
            .output()
            .is_ok_and(|o| o.status.success())
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(to, link).is_ok()
    }
}

#[test]
fn a_worker_folder_can_never_be_the_seeds_source_or_destination() {
    let (t, repo, seeds) = layout("tricks");
    let worktrees = t.0.join(".sugento-worktrees");
    let worker = worktrees.join("w-One");
    fs::create_dir_all(&worker).unwrap();
    let good = seed_folder(&seeds, &repo);
    assert!(check_folder(&repo, &good, std::slice::from_ref(&worker)).is_ok());

    let mut tricks: Vec<(&str, PathBuf)> = vec![
        ("the worker itself", worker.clone()),
        ("dot dot", worktrees.join("x").join("..").join("w-One")),
        (
            "dot dot to the folder",
            worktrees.join("w-One").join("sub").join(".."),
        ),
        ("upper case", worktrees.join("W-ONE")),
        ("lower case", worktrees.join("w-one")),
        ("inside the worker", worker.join("target")),
        (
            "inside a missing part of the worker",
            worker.join("a").join("..").join("b"),
        ),
        ("the worktrees folder", worktrees.clone()),
        ("around all workers", t.0.clone()),
        ("the repo", repo.clone()),
        ("inside the repo", repo.join("seeds")),
    ];
    // A link (a junction on Windows) to the worker, and one to its parent.
    let to_worker = seeds.join("looks-fine");
    if link(&to_worker, &worker) {
        tricks.push(("a link to the worker", to_worker.clone()));
        tricks.push(("below a link to the worker", to_worker.join("inner")));
    }
    let to_worktrees = seeds.join("looks-fine-too");
    if link(&to_worktrees, &worktrees) {
        tricks.push((
            "below a link to the worktrees folder",
            to_worktrees.join("w-two"),
        ));
    }
    for (what, seed) in &tricks {
        assert!(
            check_folder(&repo, seed, std::slice::from_ref(&worker)).is_err(),
            "{what}: {seed:?}"
        );
    }
    // A worker git lists (not only one the app knows) counts too.
    let listed = worktrees.join("listed");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            &listed.to_string_lossy(),
        ],
    );
    assert!(check_folder(&repo, &listed.join("x"), &[]).is_err());
    assert!(check_folder(&repo, &good, &[]).is_ok());
}

#[test]
fn a_seed_that_sits_where_a_worker_folder_is_is_not_used_as_a_source() {
    let (t, repo, seeds) = layout("source");
    let worker = t.0.join(".sugento-worktrees/w1");
    // A "seeds folder" that is really the worktrees folder: the seed would be
    // a worker's folder.
    let evil_root = t.0.join(".sugento-worktrees");
    let folder = seed_folder(&evil_root, &repo);
    fs::create_dir_all(folder.join("current/target")).unwrap();
    fs::write(folder.join("current/target/a"), "a").unwrap();
    fs::write(
        folder.join("finished.json"),
        r#"{"commit":"abc","lock":"","finished":1,"bytes":1}"#,
    )
    .unwrap();
    assert!(finished_source(&repo, &evil_root, std::slice::from_ref(&worker)).is_none());
    // And a build is refused there too.
    let _turn = turn();
    match go(&repo, &evil_root, &machine(), &fake) {
        Report::Skipped(line) => assert!(
            line.contains("worker folder") || line.contains("worktrees"),
            "{line}"
        ),
        other => panic!("{other:?}"),
    }
    assert!(!seeds.join("x").exists());
}

#[test]
fn a_new_worker_is_seeded_from_the_finished_app_seed_and_never_into_the_seed() {
    let _turn = turn();
    let (t, repo, seeds) = layout("use");
    let worker = t.0.join(".sugento-worktrees/w-new");
    fs::create_dir_all(&worker).unwrap();
    let env = crate::seed::Env {
        free_bytes: plenty,
        margin: 0,
        deadline: std::time::Instant::now() + Duration::from_secs(60),
        quiet: Duration::from_secs(0),
        cancel: std::sync::Arc::new(AtomicBool::new(false)),
        budget: Default::default(),
        hard_links: true,
    };
    let want = [("target".to_owned(), true)];
    // No finished seed: one line, no copy, no crash.
    let lines = crate::seed::run_with(&repo, &worker, &want, false, Some(&seeds), &env);
    assert!(
        lines.iter().any(|l| l.contains("not finished")),
        "{lines:?}"
    );
    assert!(!worker.join("target").exists());
    // After a build the worker gets the seed's target.
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    let lines = crate::seed::run_with(&repo, &worker, &want, false, Some(&seeds), &env);
    assert!(lines.iter().any(|l| l.contains("done")), "{lines:?}");
    assert_eq!(
        fs::read_to_string(worker.join("target/built.txt")).unwrap(),
        "built"
    );
    // A worker folder that IS the seed's folder is never seeded.
    let current = seed_folder(&seeds, &repo).join("current");
    let before = fs::read_dir(&current).unwrap().count();
    let lines = crate::seed::run_with(&repo, &current, &want, false, Some(&seeds), &env);
    assert!(lines.iter().any(|l| l.contains("skipped")), "{lines:?}");
    assert_eq!(fs::read_dir(&current).unwrap().count(), before);
}

// ---- review fixes -------------------------------------------------------

#[test]
fn a_child_that_writes_a_lot_to_stderr_does_not_hang() {
    // More than any pipe holds (64 KB on Linux, 4 KB on Windows). Few, long
    // lines: the child runs at a low priority, and a `cmd` loop of thousands
    // of short echoes is starved for minutes on a busy machine.
    #[cfg(windows)]
    let mut command = {
        let mut c = std::process::Command::new("cmd");
        let line = "x".repeat(2000);
        c.args([
            "/C",
            &format!("for /L %i in (1,1,200) do @echo {line} 1>&2"),
        ]);
        c
    };
    #[cfg(unix)]
    let mut command = {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", "head -c 300000 /dev/zero | tr '\\0' x >&2"]);
        c
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let watchdog = cancel.clone();
    let guard = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(60));
        watchdog.store(true, Ordering::Relaxed);
    });
    assert_eq!(
        run_one(command, "noisy", &cancel, 0, Path::new(".")),
        Ok(())
    );
    assert!(
        !cancel.load(Ordering::Relaxed),
        "it hung until the watchdog"
    );
    drop(guard);
}

#[test]
fn a_link_at_next_or_current_never_removes_a_worker_folder() {
    let _turn = turn();
    let (t, repo, seeds) = layout("link-delete");
    let worker = t.0.join(".sugento-worktrees/w-live");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            &worker.to_string_lossy(),
        ],
    );
    fs::write(worker.join("unsaved.txt"), "work").unwrap();
    let folder = seed_folder(&seeds, &repo);
    fs::create_dir_all(&folder).unwrap();
    for name in ["next", "current", "old"] {
        if !link(&folder.join(name), &worker) {
            return; // links are not allowed on this machine
        }
        remove_part(&repo, &folder, name);
        assert!(
            worker.join("unsaved.txt").is_file(),
            "{name}: worker work was deleted"
        );
        assert!(git(&repo, &["worktree", "list", "--porcelain"]).contains("w-live"));
        assert!(
            std::fs::symlink_metadata(folder.join(name)).is_err(),
            "{name}: link stays"
        );
    }
    // A full build with a link planted at `next`, then a switch-off delete
    // with one at `current`.
    assert!(link(&folder.join("next"), &worker));
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    assert!(worker.join("unsaved.txt").is_file());
    fs::remove_dir_all(folder.join("current")).unwrap_or(());
    let _ = git(&repo, &["worktree", "prune"]);
    assert!(link(&folder.join("current"), &worker));
    delete(&repo, &seeds);
    assert!(worker.join("unsaved.txt").is_file());
}

#[test]
fn switching_off_stops_a_build_and_it_never_puts_the_seed_back() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("off");
    let flag = AtomicBool::new(false);
    // The user switches off while the build runs.
    let build = |cwd: &Path, c: &[Vec<String>], cancel: &AtomicBool| {
        fake(cwd, c, cancel).unwrap();
        cancel.store(true, Ordering::Relaxed);
        Ok(())
    };
    let report = refresh(&repo, &seeds, &[], &machine(), &build, &flag);
    assert!(matches!(report, Report::Failed(_)), "{report:?}");
    let folder = seed_folder(&seeds, &repo);
    assert!(finished_source(&repo, &seeds, &[]).is_none());
    assert!(!folder.join("current").exists() && !folder.join("next").exists());
    // The registry: a running build of the repo gets its flag set.
    let mine = std::sync::Arc::new(AtomicBool::new(false));
    running().push((repo_id(&repo), mine.clone()));
    switch_off(&repo);
    assert!(mine.load(Ordering::Relaxed));
    running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &mine));
}

#[test]
fn a_swap_that_fails_keeps_the_old_seed() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("swap");
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    let old = finished_source(&repo, &seeds, &[]).unwrap().1;
    commit_more(&repo, 1, "lock two\n");
    fn later() -> u64 {
        5_000_000 + MIN_GAP + 1
    }
    let m = Machine {
        now: later,
        ..machine()
    };
    // The new build breaks its own folder, so it cannot be moved in.
    let sabotage = |cwd: &Path, c: &[Vec<String>], cancel: &AtomicBool| {
        fake(cwd, c, cancel).unwrap();
        fs::remove_file(cwd.join(".git")).unwrap();
        Ok(())
    };
    let report = go(&repo, &seeds, &m, &sabotage);
    assert!(matches!(report, Report::Failed(_)), "{report:?}");
    let (current, marker) = finished_source(&repo, &seeds, &[]).expect("the old seed is lost");
    assert_eq!(marker, old);
    assert!(current.join("target/built.txt").is_file());
    assert!(!seed_folder(&seeds, &repo).join("old").exists());
}

/// A long-running child, as a command.
fn sleeper() -> std::process::Command {
    #[cfg(windows)]
    let mut c = {
        let mut c = std::process::Command::new("ping");
        c.args(["-n", "60", "127.0.0.1"]);
        c
    };
    #[cfg(unix)]
    let mut c = {
        let mut c = std::process::Command::new("sleep");
        c.arg("60");
        c
    };
    c.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    c
}

#[test]
fn the_build_is_stopped_when_the_disk_falls_under_the_margin() {
    let cancel = AtomicBool::new(false);
    // A margin no disk has: the first look (after a few seconds) stops it.
    // The sleeper would only end by itself with `Ok`, so the "disk" error is
    // the proof it was stopped, with no clock involved.
    let result = run_one(sleeper(), "sleeper", &cancel, u64::MAX / 2, Path::new("."));
    assert!(
        result.unwrap_err().contains("disk"),
        "not stopped for the disk"
    );
}

#[test]
fn stopping_a_build_ends_what_it_started_too() {
    let t = Temp::new("tree");
    let file = t.0.join("ticks.txt");
    // A child that starts a grandchild which keeps writing to a file.
    #[cfg(windows)]
    let command = {
        let mut c = std::process::Command::new("cmd");
        c.arg("/C").raw_arg(format!(
            "cmd /C \"for /L %i in (1,1,300) do @(echo x>>{} & ping -n 2 127.0.0.1 >nul)\"",
            file.display()
        ));
        c
    };
    #[cfg(unix)]
    let command = {
        let mut c = std::process::Command::new("sh");
        c.args([
            "-c",
            &format!(
                "sh -c 'while true; do echo x >> {}; sleep 0.3; done' & wait",
                file.display()
            ),
        ]);
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut c, || {
                libc::setpgid(0, 0);
                Ok(())
            });
        }
        c
    };
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let watched = file.clone();
    std::thread::spawn(move || {
        // Stop once the grandchild has written (or after a long wait).
        for _ in 0..1200 {
            if watched.is_file() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(500));
        stop.store(true, Ordering::Relaxed);
    });
    let result = run_one(command, "tree", &cancel, 0, Path::new("."));
    assert!(
        result.as_ref().is_err_and(|e| e.contains("stopped")),
        "{result:?}"
    );
    std::thread::sleep(Duration::from_millis(500));
    let first = fs::metadata(&file).map_or(0, |m| m.len());
    assert!(first > 0, "the grandchild never wrote");
    std::thread::sleep(Duration::from_secs(3));
    let later = fs::metadata(&file).map_or(0, |m| m.len());
    assert_eq!(first, later, "the grandchild kept writing after the stop");
}

#[test]
fn a_delete_belongs_to_the_build_it_stopped_not_to_a_newer_one() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("off-on");
    let folder = seed_folder(&seeds, &repo);
    fs::create_dir_all(folder.join("next")).unwrap();
    fs::write(folder.join("next/work.txt"), "new build").unwrap();
    // Off while build A runs.
    let a = std::sync::Arc::new(AtomicBool::new(false));
    running().push((repo_id(&repo), a.clone()));
    let stopped = switch_off(&repo);
    assert_eq!(stopped.len(), 1);
    assert!(a.load(Ordering::Relaxed));
    // A ends, and the user switched on again: build B owns the folder.
    let b = std::sync::Arc::new(AtomicBool::new(false));
    running().push((repo_id(&repo), b.clone()));
    running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &a));
    delete_after(&repo, &seeds, stopped);
    assert!(
        folder.join("next/work.txt").is_file(),
        "the old delete removed the new build"
    );
    // With no newer build, the same delete does its work.
    running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &b));
    delete_after(&repo, &seeds, Vec::new());
    assert!(!folder.exists());
}

#[test]
fn switching_off_during_a_build_ends_with_no_seed_folder() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("off-during");
    let folder = seed_folder(&seeds, &repo);
    let flag = claim(&repo_id(&repo)).unwrap();
    let (built, started) = std::sync::mpsc::channel::<()>();
    let worker = {
        let (repo, seeds, flag) = (repo.clone(), seeds.clone(), flag.clone());
        std::thread::spawn(move || {
            // A build that runs until it is stopped. It tells the test once
            // it has made its output, so the test does not poll for it.
            let build = |cwd: &Path, c: &[Vec<String>], cancel: &AtomicBool| {
                fake(cwd, c, cancel).unwrap();
                built.send(()).unwrap();
                while !cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err("stopped".to_owned())
            };
            let report = refresh(&repo, &seeds, &[], &machine(), &build, &flag);
            running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &flag));
            report
        })
    };
    // The limit only ends a lost build; a busy machine cannot run it out.
    started
        .recv_timeout(Duration::from_secs(120))
        .expect("the build never started");
    assert!(
        folder.join("next/target/built.txt").is_file(),
        "the build made no output"
    );
    // What the switch does: stop what runs, then delete after it ended.
    let stopped = switch_off(&repo);
    assert_eq!(stopped.len(), 1);
    delete_after(&repo, &seeds, stopped);
    assert!(matches!(worker.join().unwrap(), Report::Failed(_)));
    assert!(!folder.exists(), "the seed folder was left behind");
}

#[test]
fn a_slow_delete_never_holds_up_a_build_start_of_another_repo() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("slow-delete");
    let other = repo_id(Path::new("another-repo"));
    let mine = repo_id(&repo);
    let during = || {
        // In the middle of the delete: the lock is free, another repo gets
        // its place at once, and this one is refused.
        assert!(deleting().iter().any(|(i, _)| *i == mine));
        let got = claim(&other).expect("another repo was held up");
        assert!(
            claim(&mine).is_none(),
            "a build started in a folder being deleted"
        );
        running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &got));
    };
    delete_hooked(&repo, &seeds, Vec::new(), &during, &|_, _| {});
    assert!(!deleting().iter().any(|(i, _)| *i == mine));
    // After the delete the repo can build again.
    let again = claim(&mine).unwrap();
    running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &again));
}

static FLIP: AtomicBool = AtomicBool::new(true);

fn flipped(_: &Path) -> bool {
    FLIP.load(Ordering::Relaxed)
}

#[test]
fn the_build_never_sends_its_output_to_a_folder_the_repo_config_names() {
    let _turn = turn();
    let t = Temp::new("target-dir");
    let project = t.0.join("proj");
    fs::create_dir_all(project.join(".cargo")).unwrap();
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
    let elsewhere = t.0.join("elsewhere");
    fs::write(
        project.join(".cargo/config.toml"),
        format!("[build]\ntarget-dir = {:?}\n", elsewhere.to_string_lossy()),
    )
    .unwrap();
    // The caller's own environment must not matter either.
    let cancel = AtomicBool::new(false);
    let commands = vec![vec![
        "cargo".to_owned(),
        "build".to_owned(),
        "--offline".to_owned(),
    ]];
    run_build(&project, &commands, &cancel).unwrap();
    assert!(
        project.join("target").is_dir(),
        "no target in the seed folder"
    );
    assert!(
        !elsewhere.exists(),
        "the repo config sent the output elsewhere"
    );
}

#[test]
fn the_current_setting_is_asked_before_the_start_and_before_the_swap() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("allowed");
    // Off just before the start: nothing is made.
    FLIP.store(false, Ordering::Relaxed);
    let m = Machine {
        allowed: flipped,
        ..machine()
    };
    match go(&repo, &seeds, &m, &fake) {
        Report::Skipped(line) => assert!(line.contains("switched off"), "{line}"),
        other => panic!("{other:?}"),
    }
    assert!(!seed_folder(&seeds, &repo).exists());
    // Off while the build runs: no swap, no marker, nothing left.
    FLIP.store(true, Ordering::Relaxed);
    let build = |cwd: &Path, c: &[Vec<String>], cancel: &AtomicBool| {
        fake(cwd, c, cancel).unwrap();
        FLIP.store(false, Ordering::Relaxed);
        Ok(())
    };
    let report = go(&repo, &seeds, &m, &build);
    assert!(matches!(report, Report::Failed(_)), "{report:?}");
    assert!(finished_source(&repo, &seeds, &[]).is_none());
    assert!(!seed_folder(&seeds, &repo).join("current").exists());
    assert!(!seed_folder(&seeds, &repo).join("next").exists());
    FLIP.store(true, Ordering::Relaxed);
}

#[test]
fn a_kick_for_a_repo_that_is_off_now_starts_nothing() {
    let (_t, repo, _seeds) = layout("kick-off");
    set_allowed(&repo, true);
    set_allowed(&repo, false);
    kick(repo.clone(), Vec::new());
    assert!(!running().iter().any(|(i, _)| *i == repo_id(&repo)));
}

#[test]
fn the_app_seed_wins_over_the_main_checkout_and_no_seed_means_no_copy() {
    let _turn = turn();
    let (t, repo, seeds) = layout("order");
    let worker = t.0.join(".sugento-worktrees/w-new");
    fs::create_dir_all(&worker).unwrap();
    // The main checkout has its own, newer-looking target.
    fs::create_dir_all(repo.join("target")).unwrap();
    fs::write(repo.join("target/who.txt"), "main checkout").unwrap();
    let env = crate::seed::Env {
        free_bytes: plenty,
        margin: 0,
        deadline: std::time::Instant::now() + Duration::from_secs(60),
        quiet: Duration::from_secs(0),
        cancel: std::sync::Arc::new(AtomicBool::new(false)),
        budget: Default::default(),
        hard_links: true,
    };
    let want = [("target".to_owned(), true)];
    // Not finished: one line, and the main checkout is NOT used instead.
    let lines = crate::seed::run_with(&repo, &worker, &want, false, Some(&seeds), &env);
    assert!(
        lines.iter().any(|l| l.contains("not finished")),
        "{lines:?}"
    );
    assert!(!worker.join("target").exists());
    // Finished: the app seed is the source.
    let build = |cwd: &Path, _: &[Vec<String>], _: &AtomicBool| {
        fs::create_dir_all(cwd.join("target")).unwrap();
        fs::write(cwd.join("target/who.txt"), "app seed").unwrap();
        Ok(())
    };
    assert!(matches!(
        go(&repo, &seeds, &machine(), &build),
        Report::Built(_)
    ));
    let lines = crate::seed::run_with(&repo, &worker, &want, false, Some(&seeds), &env);
    assert!(lines.iter().any(|l| l.contains("done")), "{lines:?}");
    assert_eq!(
        fs::read_to_string(worker.join("target/who.txt")).unwrap(),
        "app seed"
    );
}

#[test]
fn the_consent_box_looks_at_the_disk_for_a_moment_only() {
    let (_t, repo, seeds) = layout("look-consent");
    let target = repo.join("target");
    fs::create_dir_all(&target).unwrap();
    for i in 0..3 {
        fs::write(target.join(format!("f{i}")), "x").unwrap();
    }
    assert_eq!(folder_bytes_until(&target, || true), (0, false));
    assert_eq!(folder_bytes_until(&target, || false), (3, true));

    // Set the deadline, count one file, then reach the deadline exactly.
    let start = std::time::Instant::now();
    let mut ticks = [start, start, start + LOOK].into_iter();
    let partial = consent_with_clock(&repo, &seeds, || ticks.next().unwrap()).unwrap();
    assert!(partial.disk.starts_with("at least"), "{}", partial.disk);
    let whole = consent_with_clock(&repo, &seeds, || start).unwrap();
    assert!(whole.disk.starts_with("about"), "{}", whole.disk);
}

#[test]
fn a_start_during_a_delete_is_kept_and_runs_when_the_delete_ends() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("kept-start");
    let mine = repo_id(&repo);
    let ran: std::sync::Mutex<Vec<(PathBuf, Vec<PathBuf>)>> = Default::default();
    let during = || {
        let workers = [PathBuf::from("w1")];
        assert!(claim_or_wait(&mine, Some((&repo, &[]))).is_none());
        // A second one replaces the first: one run after the delete.
        assert!(claim_or_wait(&mine, Some((&repo, &workers))).is_none());
        assert!(
            ran.lock().unwrap().is_empty(),
            "ran before the delete ended"
        );
    };
    let again = |path: PathBuf, workers: Vec<PathBuf>| ran.lock().unwrap().push((path, workers));
    delete_hooked(&repo, &seeds, Vec::new(), &during, &again);
    let ran = ran.lock().unwrap();
    assert_eq!(ran.len(), 1);
    assert_eq!(ran[0].0, repo);
    assert_eq!(ran[0].1, vec![PathBuf::from("w1")]);
}

#[test]
fn a_seed_whose_marker_is_gone_is_not_a_source_even_with_its_files_there() {
    // The delete removes the marker before anything of `current`, so a seed
    // that is half deleted looks exactly like this and is never used.
    let _turn = turn();
    let (_t, repo, seeds) = layout("half");
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    let folder = seed_folder(&seeds, &repo);
    assert!(finished_source(&repo, &seeds, &[]).is_some());
    std::fs::remove_file(folder.join("finished.json")).unwrap();
    assert!(folder.join("current/target/built.txt").is_file());
    assert!(finished_source(&repo, &seeds, &[]).is_none());
    delete_hooked(&repo, &seeds, Vec::new(), &|| {}, &|_, _| {});
    assert!(!folder.exists());
}

#[test]
fn turning_off_works_from_the_repo_path_alone() {
    let (_t, repo, _seeds) = layout("turn-off");
    set_allowed(&repo, true);
    let flag = std::sync::Arc::new(AtomicBool::new(false));
    running().push((repo_id(&repo), flag.clone()));
    // No seeds folder known: nothing is deleted, but it is off and stopped.
    turn_off(&repo, None, false);
    assert!(!allowed(&repo));
    assert!(flag.load(Ordering::Relaxed));
    running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &flag));
}

#[test]
fn a_swap_waits_for_a_copy_that_reads_the_seed_and_new_copies_wait_for_the_swap() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("readers");
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    let first = finished_source(&repo, &seeds, &[]).unwrap().1;
    commit_more(&repo, 1, "lock two\n");
    fn later() -> u64 {
        5_000_000 + MIN_GAP + 1
    }
    let m = Machine {
        now: later,
        ..machine()
    };
    // A copy is in flight when the next build is ready to swap in.
    let reading = read_guard(&repo).expect("no swap runs yet");
    let (repo2, seeds2) = (repo.clone(), seeds.clone());
    let swapper = std::thread::spawn(move || go(&repo2, &seeds2, &m, &fake));
    std::thread::sleep(Duration::from_millis(2500));
    let (current, marker) = finished_source(&repo, &seeds, &[]).unwrap();
    assert_eq!(marker, first, "swapped under a copy that was reading");
    assert!(current.join("target/built.txt").is_file());
    drop(reading);
    let report = swapper.join().unwrap();
    assert!(matches!(report, Report::Built(_)), "{report:?}");
    assert_ne!(
        finished_source(&repo, &seeds, &[]).unwrap().1.commit,
        first.commit
    );
    assert!(!seed_folder(&seeds, &repo).join("old").exists());
    // During a swap no copy starts.
    let held = begin_swap(&repo, &AtomicBool::new(false), Duration::from_secs(1)).unwrap();
    assert!(read_guard(&repo).is_none());
    drop(held);
    assert!(read_guard(&repo).is_some());
}

#[test]
fn the_start_up_pass_deletes_the_seed_of_a_repo_that_is_off() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("startup");
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    assert!(finished_source(&repo, &seeds, &[]).is_some());
    clean_off(vec![repo.clone()], &seeds);
    assert!(!seed_folder(&seeds, &repo).exists());
    assert!(finished_source(&repo, &seeds, &[]).is_none());
}

#[test]
fn the_delete_waits_for_a_stopped_build_however_long_it_takes() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("long-wait");
    let folder = seed_folder(&seeds, &repo);
    fs::create_dir_all(folder.join("next")).unwrap();
    let flag = std::sync::Arc::new(AtomicBool::new(false));
    running().push((repo_id(&repo), flag.clone()));
    let stopped = switch_off(&repo);
    assert!(flag.load(Ordering::Relaxed));
    let (repo2, seeds2) = (repo.clone(), seeds.clone());
    let deleter = std::thread::spawn(move || delete_after(&repo2, &seeds2, stopped));
    // The delete looks at the running list every 200 ms. While the build has
    // not ended, nothing may be deleted and the delete may not return. A
    // slow machine can only make this look early (weaker), never fail it.
    std::thread::sleep(Duration::from_millis(1000));
    assert!(!deleter.is_finished(), "did not wait");
    assert!(folder.exists(), "deleted while the build was still running");
    // The build ends; only now may the delete finish.
    running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &flag));
    deleter.join().unwrap();
    assert!(!folder.exists());
}

#[test]
fn off_then_on_again_while_the_stopped_build_ends_deletes_nothing() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("off-on-delete");
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    let flag = std::sync::Arc::new(AtomicBool::new(false));
    running().push((repo_id(&repo), flag.clone()));
    set_allowed(&repo, false);
    let stopped = switch_off(&repo);
    // The user switches on again before the stopped build has cleaned up.
    set_allowed(&repo, true);
    let ender = {
        let flag = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &flag));
        })
    };
    delete_after(&repo, &seeds, stopped);
    ender.join().unwrap();
    assert!(
        finished_source(&repo, &seeds, &[]).is_some(),
        "a seed that is on was deleted"
    );
    set_allowed(&repo, false);
}

#[test]
fn a_repo_in_two_projects_is_cleaned_only_when_off_in_both() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("two-projects");
    let other = repo.parent().unwrap().join("other-repo");
    let all = [
        (repo.clone(), false),
        (repo.clone(), true),
        (other.clone(), false),
        (other.clone(), false),
    ];
    assert_eq!(off_repos(&all), vec![other.clone()]);
    // And even if it were handed over, the delete asks the setting again.
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    set_allowed(&repo, true);
    clean_off(vec![repo.clone()], &seeds);
    assert!(finished_source(&repo, &seeds, &[]).is_some());
    set_allowed(&repo, false);
    clean_off(off_repos(&[(repo.clone(), false)]), &seeds);
    assert!(!seed_folder(&seeds, &repo).exists());
}

#[test]
fn turning_off_in_one_project_leaves_another_project_that_is_still_on() {
    let _turn = turn();
    let (_t, repo, seeds) = layout("two-on");
    assert!(matches!(
        go(&repo, &seeds, &machine(), &fake),
        Report::Built(_)
    ));
    set_allowed(&repo, true);
    let flag = std::sync::Arc::new(AtomicBool::new(false));
    running().push((repo_id(&repo), flag.clone()));
    // Project B turns it off; project A still has it on.
    turn_off(&repo, Some(seeds.clone()), true);
    assert!(allowed(&repo), "A's setting was cleared");
    assert!(!flag.load(Ordering::Relaxed), "A's build was stopped");
    running().retain(|(_, f)| !std::sync::Arc::ptr_eq(f, &flag));
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        finished_source(&repo, &seeds, &[]).is_some(),
        "A's seed was deleted"
    );
    // When no project has it on, the same call stops and deletes.
    turn_off(&repo, Some(seeds.clone()), false);
    assert!(!allowed(&repo));
    // The delete runs on a thread of its own. The limit only ends a lost
    // delete; a busy machine cannot run it out.
    let limit = std::time::Instant::now() + Duration::from_secs(120);
    while seed_folder(&seeds, &repo).exists() && std::time::Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!seed_folder(&seeds, &repo).exists());
}
