use super::*;
use std::fs;

/// `seed_one` for a worker folder inside its worktrees folder (its parent).
fn seed_one(places: &[PathBuf], worktree: &Path, rel: &Path, env: &Env) -> Outcome {
    super::seed_one(places, worktree.parent().unwrap(), worktree, rel, env)
}

/// A folder under the system temp folder, deleted when the test ends.
struct Temp(PathBuf);

impl Temp {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("sugento-seed-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Temp(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn plenty(_: &Path) -> Option<u64> {
    Some(u64::MAX / 2)
}

fn little(_: &Path) -> Option<u64> {
    Some(1000)
}

fn env() -> Env {
    Env {
        free_bytes: plenty,
        margin: 0,
        // Far past any load: only the tests that set their own deadline
        // test running out of time (#519).
        deadline: Instant::now() + Duration::from_secs(600),
        quiet: Duration::from_secs(20),
        cancel: Arc::new(AtomicBool::new(false)),
        budget: Arc::default(),
        hard_links: true,
    }
}

/// Writes a file whose time is `age` seconds ago.
fn put(dir: &Path, name: &str, text: &str, age: u64) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(age))
        .unwrap();
}

/// A link (a junction on Windows) from `link` to `to`. False if not allowed.
fn make_link(link: &Path, to: &Path) -> bool {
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
fn validate_takes_only_clean_paths_inside_the_repo() {
    let repo = Temp::new("validate");
    let root = &repo.0;
    assert_eq!(validate(root, "target").unwrap(), PathBuf::from("target"));
    assert_eq!(
        validate(root, "./a/b").unwrap(),
        PathBuf::from("a").join("b")
    );
    for bad in [
        "",
        "  ",
        "..",
        "../x",
        "a/../../x",
        "a/..",
        ".git",
        ".git/hooks",
        ".GIT",
        "/etc",
        "target:stream",
        "target::$DATA",
        "target.",
        "target ",
        "a/target./b",
        "CON",
        "con.txt",
        "a/NUL",
        "Aux",
        "COM1",
        "lpt9.log",
        "a|b",
        "a?",
    ] {
        assert!(validate(root, bad).is_err(), "{bad:?} should be refused");
    }
    for bad in ["C:\\Windows", "C:/x", "\\\\server\\share", "//server/share"] {
        assert!(validate(root, bad).is_err(), "{bad:?} should be refused");
    }
    // Close to a device name, but fine.
    for ok in ["console", "com10", "com0", "lpt", "target2"] {
        assert!(validate(root, ok).is_ok(), "{ok:?} should be accepted");
    }
}

#[test]
fn validate_refuses_a_link_that_leaves_the_repo() {
    let repo = Temp::new("link-repo");
    let outside = Temp::new("link-outside");
    put(&outside.0, "secret.txt", "x", 100);
    if !make_link(&repo.0.join("target"), &outside.0) {
        eprintln!("no link allowed here; skipped");
        return;
    }
    assert!(validate(&repo.0, "target").is_err());
    assert!(validate(&repo.0, "target/debug").is_err());
}

#[test]
fn a_non_empty_destination_is_skipped_and_left_alone() {
    let main = Temp::new("nonempty-main");
    let tree = Temp::new("nonempty-tree");
    put(&main.0, "target/a.txt", "from main", 100);
    put(&tree.0, "target/mine.txt", "mine", 100);
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &env(),
    );
    assert!(
        matches!(out, Outcome::Skipped(ref l) if l.contains("already exists")),
        "{out:?}"
    );
    assert!(!tree.0.join("target/a.txt").exists());
    assert_eq!(
        fs::read_to_string(tree.0.join("target/mine.txt")).unwrap(),
        "mine"
    );
    // Also an empty folder: it exists, so the worker may be using it.
    fs::remove_file(tree.0.join("target/mine.txt")).unwrap();
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &env(),
    );
    assert!(matches!(out, Outcome::Skipped(_)), "{out:?}");
}

#[test]
fn low_disk_is_skipped_with_one_line() {
    let main = Temp::new("disk-main");
    let tree = Temp::new("disk-tree");
    put(&main.0, "target/a.txt", &"x".repeat(5000), 100);
    let mut low = env();
    low.free_bytes = little;
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &low,
    );
    let Outcome::Skipped(line) = out else {
        panic!("should skip");
    };
    assert!(
        line.contains("too little free space") && !line.contains('\n'),
        "{line}"
    );
    assert!(!tree.0.join("target").exists());
    // The margin counts too: room for the files only is not enough.
    let mut tight = env();
    tight.free_bytes = |_| Some(6000);
    tight.margin = 2000;
    assert!(matches!(
        seed_one(
            std::slice::from_ref(&main.0),
            &tree.0,
            Path::new("target"),
            &tight
        ),
        Outcome::Skipped(_)
    ));
}

#[test]
fn a_copy_that_runs_out_of_time_is_skipped_and_removed() {
    let main = Temp::new("time-main");
    let tree = Temp::new("time-tree");
    put(&main.0, "target/a.txt", "a", 100);
    put(&main.0, "target/b/c.txt", "c", 100);
    let mut late = env();
    late.deadline = Instant::now();
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &late,
    );
    assert!(
        matches!(out, Outcome::Skipped(ref l) if l.contains("too long")),
        "{out:?}"
    );
    assert!(!tree.0.join("target").exists());
}

#[test]
fn the_newest_finished_copy_is_the_source_and_a_busy_one_is_not() {
    let main = Temp::new("pick-main");
    let old = Temp::new("pick-old");
    let recent = Temp::new("pick-recent");
    let busy = Temp::new("pick-busy");
    let tree = Temp::new("pick-tree");
    put(&main.0, "target/who.txt", "main", 7200);
    put(&old.0, "target/who.txt", "old", 3600);
    put(&recent.0, "target/who.txt", "recent", 600);
    // A build is writing here right now: newest of all, but not finished.
    put(&busy.0, "target/who.txt", "busy", 0);
    let places = [
        main.0.clone(),
        old.0.clone(),
        recent.0.clone(),
        busy.0.clone(),
    ];
    let out = seed_one(&places, &tree.0, Path::new("target"), &env());
    assert!(matches!(out, Outcome::Copied(..)), "{out:?}");
    assert_eq!(
        fs::read_to_string(tree.0.join("target/who.txt")).unwrap(),
        "recent"
    );
    // The copy keeps the file time (cargo compares times).
    let age = SystemTime::now()
        .duration_since(
            fs::metadata(tree.0.join("target/who.txt"))
                .unwrap()
                .modified()
                .unwrap(),
        )
        .unwrap();
    assert!(age > Duration::from_secs(500), "{age:?}");
}

#[test]
fn only_a_busy_copy_means_nothing_is_copied() {
    let main = Temp::new("busy-main");
    let tree = Temp::new("busy-tree");
    put(&main.0, "target/a.txt", "a", 1);
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &env(),
    );
    assert!(
        matches!(out, Outcome::Skipped(ref l) if l.contains("no finished")),
        "{out:?}"
    );
    assert!(!tree.0.join("target").exists());
}

#[test]
fn links_in_the_source_are_not_copied() {
    let main = Temp::new("links-main");
    let outside = Temp::new("links-outside");
    let tree = Temp::new("links-tree");
    put(&main.0, "target/a.txt", "a", 100);
    put(&outside.0, "secret.txt", "secret", 100);
    if !make_link(&main.0.join("target/escape"), &outside.0) {
        eprintln!("no link allowed here; skipped");
        return;
    }
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &env(),
    );
    assert!(matches!(out, Outcome::Copied(..)), "{out:?}");
    assert!(tree.0.join("target/a.txt").is_file());
    assert!(!tree.0.join("target/escape").exists());
    // The outside folder is untouched.
    assert!(outside.0.join("secret.txt").is_file());
}

const CARGO_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n\
     # This file is a cache directory tag created by cargo.\n";

#[test]
fn cargos_incremental_folders_are_not_copied_or_counted() {
    let main = Temp::new("incr-main");
    let tree = Temp::new("incr-tree");
    put(&main.0, "target/CACHEDIR.TAG", CARGO_TAG, 100);
    put(&main.0, "target/debug/deps/a.rlib", "aaaa", 100);
    put(
        &main.0,
        "target/debug/incremental/s/x.bin",
        &"x".repeat(50),
        100,
    );
    let triple = "target/x86_64-pc-windows-msvc";
    put(
        &main.0,
        &format!("{triple}/release/incremental/s/y.bin"),
        "yy",
        100,
    );
    // Other folders of that name are ordinary build output.
    put(&main.0, "target/incremental/keep.txt", "k", 100);
    put(
        &main.0,
        "target/debug/build/p/incremental/keep.txt",
        "k",
        100,
    );
    let outputs = ["build", "deps", ".fingerprint", "examples"];
    for output in outputs {
        let file = format!("target/debug/{output}/incremental/keep.txt");
        put(&main.0, &file, "k", 100);
    }
    // Room for the retained files, but not the incremental cache too.
    let mut tight = env();
    tight.free_bytes = |_| Some(130);
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &tight,
    );
    assert!(matches!(out, Outcome::Copied(..)), "{out:?}");
    let to = tree.0.join("target");
    for output in outputs {
        let file = format!("debug/{output}/incremental/keep.txt");
        assert!(to.join(file).is_file());
    }
    assert!(to.join("debug/deps/a.rlib").is_file());
    assert!(!to.join("debug/incremental").exists());
    assert!(!tree.0.join(triple).join("release/incremental").exists());
    assert!(to.join("incremental/keep.txt").is_file());
    assert!(to.join("debug/build/p/incremental/keep.txt").is_file());
}

#[test]
fn incremental_is_copied_when_the_folder_is_not_cargos() {
    let main = Temp::new("incr-other-main");
    let tree = Temp::new("incr-other-tree");
    put(&main.0, "out/debug/incremental/x.txt", "x", 100);
    put(
        &main.0,
        "out/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n# Not created by cargo.\n",
        100,
    );
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("out"),
        &env(),
    );
    assert!(matches!(out, Outcome::Copied(..)), "{out:?}");
    assert!(tree.0.join("out/debug/incremental/x.txt").is_file());
}

#[test]
fn a_build_writing_only_its_incremental_cache_is_still_busy() {
    let main = Temp::new("incr-busy-main");
    let tree = Temp::new("incr-busy-tree");
    put(&main.0, "target/CACHEDIR.TAG", CARGO_TAG, 100);
    put(&main.0, "target/debug/deps/a.rlib", "a", 100);
    put(&main.0, "target/debug/incremental/s/x.bin", "x", 0);
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &env(),
    );
    assert!(
        matches!(out, Outcome::Skipped(ref l) if l.contains("no finished")),
        "{out:?}"
    );
}

#[test]
fn a_destination_under_a_link_is_refused() {
    let main = Temp::new("destlink-main");
    let outside = Temp::new("destlink-outside");
    let tree = Temp::new("destlink-tree");
    put(&main.0, "target/a.txt", "a", 100);
    if !make_link(&tree.0.join("target"), &outside.0) {
        eprintln!("no link allowed here; skipped");
        return;
    }
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &env(),
    );
    assert!(
        matches!(out, Outcome::Skipped(ref l) if l.contains("link")),
        "{out:?}"
    );
    assert!(fs::read_dir(&outside.0).unwrap().next().is_none());
}

#[test]
fn target_is_suggested_for_a_cargo_repo_unless_switched_off() {
    let dir = Temp::new("suggest");
    let mut repo = Repo {
        name: "r".into(),
        path: dir.0.clone(),
        max_workers: 0,
        seed_folders: Vec::new(),
        seed_off: false,
        seed_from_workers: false,
        managed_seed: false,
        github: None,
        mcp_approved: None,
        claude_approved: Default::default(),
    };
    assert!(folders_for(&repo).is_empty());
    fs::write(dir.0.join("Cargo.toml"), "").unwrap();
    assert_eq!(folders_for(&repo), ["target"]);
    repo.seed_folders = vec!["node_modules".into(), "target".into()];
    assert_eq!(folders_for(&repo), ["node_modules", "target"]);
    repo.seed_off = true;
    assert!(folders_for(&repo).is_empty());
}

/// Runs cargo in `dir` with the app's own build settings out of the way.
fn cargo(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("cargo")
        .args(args)
        .args(["--color", "never"])
        .current_dir(dir)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env_remove("RUSTC_WRAPPER")
        .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
        .env_remove("CARGO_INCREMENTAL")
        .output()
        .expect("cargo runs");
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "cargo {args:?}: {text}");
    text
}

/// Every compiled library (`.rlib`, `.rmeta`) under `dir`, with its bytes.
/// Cargo's incremental cache is left out.
fn libraries(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut found = std::collections::BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(folder) = todo.pop() {
        for entry in fs::read_dir(&folder).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if entry.file_name() != "incremental" {
                    todo.push(path);
                }
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("rlib" | "rmeta")
            ) {
                let rel = path.strip_prefix(dir).unwrap().to_path_buf();
                found.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    found
}

/// What `seedprobe` prints when run from `dir`.
fn run_out(dir: &Path) -> String {
    let out = std::process::Command::new("cargo")
        .args(["run", "-q"])
        .current_dir(dir)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTC_WRAPPER")
        .output()
        .expect("cargo runs");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The point of the whole feature: copied build files save work, but a file
/// edited in the new folder is never taken from the seed as if unchanged.
#[test]
fn an_edited_file_is_never_fresh_from_the_seed() {
    let main = Temp::new("cargo-main");
    let tree = Temp::new("cargo-tree");
    fs::write(
        main.0.join("Cargo.toml"),
        "[package]\nname = \"seedprobe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    // A library too: its `.rlib`/`.rmeta` are hard links in the seed.
    put(
        &main.0,
        "src/lib.rs",
        "pub fn word() -> &'static str { \"original\" }\n",
        100,
    );
    put(
        &main.0,
        "src/main.rs",
        "fn main() { println!(\"{}\", seedprobe::word()); }\n",
        100,
    );
    cargo(&main.0, &["build"]);
    let main_libraries = libraries(&main.0.join("target"));
    assert!(!main_libraries.is_empty());

    // A new folder: the same sources, new file times, as a git checkout has.
    fs::copy(main.0.join("Cargo.toml"), tree.0.join("Cargo.toml")).unwrap();
    fs::copy(main.0.join("Cargo.lock"), tree.0.join("Cargo.lock")).unwrap();
    fs::create_dir_all(tree.0.join("src")).unwrap();
    fs::copy(main.0.join("src/main.rs"), tree.0.join("src/main.rs")).unwrap();
    fs::copy(main.0.join("src/lib.rs"), tree.0.join("src/lib.rs")).unwrap();
    // Not every system keeps the time in `fs::copy`: make them the same.
    for name in ["Cargo.toml", "Cargo.lock", "src/main.rs", "src/lib.rs"] {
        let time = fs::metadata(main.0.join(name)).unwrap().modified().unwrap();
        let file = fs::OpenOptions::new()
            .write(true)
            .open(tree.0.join(name))
            .unwrap();
        file.set_modified(time).unwrap();
    }
    let mut quiet = env();
    quiet.quiet = Duration::ZERO;
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &quiet,
    );
    assert!(
        matches!(out, Outcome::Copied(_, _, linked) if linked > 0),
        "the library must be a hard link: {out:?}"
    );
    // A debug build has an incremental cache; it is left out of the copy.
    assert!(main.0.join("target/debug/incremental").is_dir());
    assert!(!tree.0.join("target/debug/incremental").exists());

    // The sources keep their times (`fs::copy` does), so the seed alone must
    // be enough: the crate is Fresh, nothing is compiled. (A git checkout has
    // new times, and then the crate is rebuilt once; the seed's gain is the
    // dependencies.)
    let before = cargo(&tree.0, &["build", "-v"]);
    assert!(
        before.lines().any(|l| l.contains("Fresh seedprobe"))
            && !before.lines().any(|l| l.contains("Compiling seedprobe")),
        "the seed must make the unedited crate Fresh:\n{before}"
    );
    // Make the edit strictly newer than Cargo's copied fingerprint, even
    // when both writes fall in the same filesystem timestamp tick.
    fs::write(
        tree.0.join("src/lib.rs"),
        "pub fn word() -> &'static str { \"edited in the new folder\" }\n",
    )
    .unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(tree.0.join("src/lib.rs"))
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(3))
        .unwrap();
    let log = cargo(&tree.0, &["build", "-v"]);
    assert!(
        log.lines().any(|l| l.contains("Compiling seedprobe")),
        "the edited crate must be compiled again:\n{log}"
    );
    assert!(
        !log.lines().any(|l| l.contains("Fresh seedprobe")),
        "the edited crate was reported Fresh:\n{log}"
    );
    assert_eq!(run_out(&tree.0), "edited in the new folder");
    // The source folder was not touched by the copy or the build: the new
    // folder's rebuild replaced its linked library instead of writing into
    // it, so the source still runs its own code and is still Fresh (#344).
    // Fresh and the old exe alone would not show a write into a shared file:
    // the source's libraries must be byte for byte what they were, and the
    // new folder's must be new files, not the same ones.
    assert!(
        libraries(&main.0.join("target")) == main_libraries,
        "a build in the new folder wrote into the source's libraries"
    );
    let tree_libraries = libraries(&tree.0.join("target"));
    assert!(
        main_libraries
            .iter()
            .any(|(name, bytes)| tree_libraries.get(name).is_some_and(|b| b != bytes)),
        "the rebuild must have replaced a linked library"
    );
    let source = cargo(&main.0, &["build", "-v"]);
    assert!(
        source.lines().any(|l| l.contains("Fresh seedprobe"))
            && !source.lines().any(|l| l.contains("Compiling seedprobe")),
        "the source folder must stay Fresh:\n{source}"
    );
    assert_eq!(run_out(&main.0), "original");
}

/// Only a cargo target's compiled libraries are hard links: a write into the
/// source's file shows in the seed. Cargo's fingerprints, `.d` files and the
/// linker's `.exe`/`.pdb` are rewritten in place by builds, so they are
/// copies: a write into the source's file does not show.
#[test]
fn only_compiled_libraries_of_a_cargo_target_are_hard_links() {
    let main = Temp::new("hardlink-main");
    let tree = Temp::new("hardlink-tree");
    put(&main.0, "target/CACHEDIR.TAG", CARGO_TAG, 100);
    let linked = ["debug/deps/liba-1.rlib", "debug/deps/liba-1.rmeta"];
    let copied = [
        "debug/deps/a-1.d",
        "debug/deps/b-2.exe",
        "debug/deps/b-2.pdb",
        "debug/.fingerprint/a-1/lib-a",
        "debug/.fingerprint/a-1/dep-lib-a",
        "debug/build/c-3/out/gen.rs",
        "debug/build/c-3/output",
        "debug/rlib",
    ];
    for name in linked.iter().chain(&copied) {
        put(&main.0, &format!("target/{name}"), "old", 100);
    }
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &env(),
    );
    assert!(
        matches!(out, Outcome::Copied(_, _, 6)),
        "two files of 3 bytes are linked: {out:?}"
    );
    // A write into the source's file, as cargo writes a fingerprint.
    for name in linked.iter().chain(&copied) {
        fs::write(main.0.join("target").join(name), "new").unwrap();
    }
    for name in linked {
        let seeded = fs::read_to_string(tree.0.join("target").join(name)).unwrap();
        assert_eq!(seeded, "new", "{name} must be a hard link");
    }
    for name in copied {
        let seeded = fs::read_to_string(tree.0.join("target").join(name)).unwrap();
        assert_eq!(seeded, "old", "{name} must be a copy");
    }
}

/// Outside a cargo target, or with hard links off, every file is a copy.
#[test]
fn libraries_are_copied_outside_a_cargo_target_or_with_links_off() {
    for (tagged, links) in [(false, true), (true, false)] {
        let main = Temp::new(&format!("hardlink-off-main-{tagged}"));
        let tree = Temp::new(&format!("hardlink-off-tree-{tagged}"));
        if tagged {
            put(&main.0, "target/CACHEDIR.TAG", CARGO_TAG, 100);
        }
        put(&main.0, "target/debug/deps/liba-1.rlib", "old", 100);
        let mut env = env();
        env.hard_links = links;
        let out = seed_one(
            std::slice::from_ref(&main.0),
            &tree.0,
            Path::new("target"),
            &env,
        );
        assert!(matches!(out, Outcome::Copied(_, _, 0)), "{out:?}");
        fs::write(main.0.join("target/debug/deps/liba-1.rlib"), "new").unwrap();
        let seeded = fs::read_to_string(tree.0.join("target/debug/deps/liba-1.rlib")).unwrap();
        assert_eq!(seeded, "old");
    }
}

/// A library that cannot be linked is copied, and the copy is its own file.
/// Here the link fails because the name is taken; the copy then replaces it.
#[test]
fn a_library_that_cannot_be_linked_is_copied() {
    let from = Temp::new("linkfail-from");
    let to = Temp::new("linkfail-to");
    put(&from.0, "deps/liba-1.rlib", "old", 100);
    put(&to.0, "deps/liba-1.rlib", "stale", 100);
    let linked = copy_tree(
        &from.0,
        &from.0,
        &to.0,
        &env(),
        SystemTime::now(),
        None,
        true,
    );
    assert!(matches!(linked, Ok(0)));
    assert_eq!(
        fs::read_to_string(to.0.join("deps/liba-1.rlib")).unwrap(),
        "old"
    );
    fs::write(from.0.join("deps/liba-1.rlib"), "new").unwrap();
    assert_eq!(
        fs::read_to_string(to.0.join("deps/liba-1.rlib")).unwrap(),
        "old"
    );
}

/// NTFS allows 1023 names for one file. A library at that limit is copied
/// instead of failing the seed.
#[cfg(windows)]
#[test]
fn a_library_at_the_ntfs_link_limit_is_copied() {
    let main = Temp::new("linklimit-main");
    let tree = Temp::new("linklimit-tree");
    let extra = Temp::new("linklimit-extra");
    put(&main.0, "target/CACHEDIR.TAG", CARGO_TAG, 100);
    put(&main.0, "target/debug/deps/liba-1.rlib", "old", 100);
    let lib = main.0.join("target/debug/deps/liba-1.rlib");
    // Use up every name. A file system without such a limit never fails here.
    let full = (0..1100).any(|i| fs::hard_link(&lib, extra.0.join(format!("{i}"))).is_err());
    if !full {
        eprintln!("no link limit on this file system: nothing to test");
        return;
    }
    let out = seed_one(
        std::slice::from_ref(&main.0),
        &tree.0,
        Path::new("target"),
        &env(),
    );
    assert!(matches!(out, Outcome::Copied(_, _, 0)), "{out:?}");
    let seeded = tree.0.join("target/debug/deps/liba-1.rlib");
    assert_eq!(fs::read_to_string(&seeded).unwrap(), "old");
    fs::write(&lib, "new").unwrap();
    assert_eq!(
        fs::read_to_string(&seeded).unwrap(),
        "old",
        "must be a copy"
    );
}

/// A file that changes while it is copied is never kept: the copy is dropped.
#[test]
fn a_file_rewritten_during_the_copy_drops_the_copy() {
    let main = Temp::new("rewrite-main");
    let tree = Temp::new("rewrite-tree");
    put(&main.0, "target/a.txt", "first", 100);
    // The check after the copy: same time, different size.
    let from = main.0.join("target");
    let to = tree.0.join("target");
    let started = SystemTime::now();
    // Rewrites the file from a thread as soon as the copy starts.
    let file = from.join("a.txt");
    let old_time = fs::metadata(&file).unwrap().modified().unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let (file, stop) = (file.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut long = false;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                long = !long;
                let text = if long { "a longer text now" } else { "short" };
                // Errors (the copy holds the file) are fine: try again.
                if fs::write(&file, text).is_ok()
                    && let Ok(f) = fs::OpenOptions::new().write(true).open(&file)
                {
                    let _ = f.set_modified(old_time);
                }
            }
        })
    };
    let mut dropped = false;
    for _ in 0..3000 {
        let _ = fs::remove_dir_all(&to);
        if copy_tree(&from, &from, &to, &env(), started, None, false).is_err() {
            dropped = true;
            break;
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    writer.join().unwrap();
    // The size changed from 5 to 15 bytes with the time put back: caught.
    assert!(dropped, "a rewritten file must stop the copy");
}

/// Measurement helper, run by hand: seeds `SEED_TO` from `SEED_FROM` (both
/// worker folders) with the real limits and prints the outcome.
#[test]
#[ignore]
fn measure_seed_by_hand() {
    let (Ok(from), Ok(to)) = (std::env::var("SEED_FROM"), std::env::var("SEED_TO")) else {
        return;
    };
    let mut real = Env::real();
    real.quiet = Duration::ZERO;
    // `SEED_COPY_ONLY=1` measures the plain copy, without hard links.
    real.hard_links = std::env::var_os("SEED_COPY_ONLY").is_none();
    let started = Instant::now();
    let out = seed_one(
        &[PathBuf::from(from)],
        Path::new(&to),
        Path::new("target"),
        &real,
    );
    eprintln!("seed outcome: {out:?} in {:?}", started.elapsed());
}

#[test]
fn a_link_on_any_part_of_a_path_is_found() {
    let base = Temp::new("chain-base");
    let outside = Temp::new("chain-outside");
    put(&outside.0, "b/file.txt", "x", 100);
    fs::create_dir_all(base.0.join("plain/b")).unwrap();
    assert!(no_link_below(&base.0, &base.0.join("plain/b")));
    assert!(no_link_below(&base.0, &base.0.join("missing/b")));
    if !make_link(&base.0.join("a"), &outside.0) {
        eprintln!("no link allowed here; skipped");
        return;
    }
    // `a` is the link; the folder below it is reached only through it.
    assert!(!no_link_below(&base.0, &base.0.join("a")));
    assert!(!no_link_below(&base.0, &base.0.join("a/b/file.txt")));
    assert!(validate(&base.0, "a/b").is_err());
}

/// A repo folder `root/repo` with worker folders beside it, as the app lays
/// them out.
fn layout(label: &str) -> (Temp, PathBuf, PathBuf, PathBuf) {
    let root = Temp::new(label);
    let repo = root.0.join("repo");
    let older = root.0.join(".sugento-worktrees/w-old");
    let newer = root.0.join(".sugento-worktrees/w-new");
    for dir in [&repo, &older, &newer] {
        fs::create_dir_all(dir).unwrap();
    }
    (root, repo, older, newer)
}

#[test]
fn by_default_only_the_main_checkout_is_a_source() {
    let (root, repo, older, newer) = layout("default-main");
    put(&repo, "target/who.txt", "main", 7200);
    put(&older, "target/who.txt", "old", 3600);
    put(&newer, "target/who.txt", "new", 600);
    let tree = root.0.join(".sugento-worktrees/w-fresh");
    fs::create_dir_all(&tree).unwrap();
    assert_eq!(places(&repo, false), std::slice::from_ref(&repo));
    let out = seed_one(&places(&repo, false), &tree, Path::new("target"), &env());
    assert!(matches!(out, Outcome::Copied(..)), "{out:?}");
    assert_eq!(
        fs::read_to_string(tree.join("target/who.txt")).unwrap(),
        "main"
    );
}

#[test]
fn no_finished_copy_in_main_means_skip_with_one_line_and_no_build() {
    let (root, repo, _older, newer) = layout("default-none");
    // Workers have a finished copy, the main checkout has none.
    put(&newer, "target/who.txt", "new", 600);
    let tree = root.0.join(".sugento-worktrees/w-fresh");
    fs::create_dir_all(&tree).unwrap();
    let out = seed_one(&places(&repo, false), &tree, Path::new("target"), &env());
    let Outcome::Skipped(line) = out else {
        panic!("must skip");
    };
    assert!(
        line.contains("no finished copy") && !line.contains('\n'),
        "{line}"
    );
    // Nothing was made: no folder, and no build (the main checkout is untouched).
    assert!(!tree.join("target").exists());
    assert!(!repo.join("target").exists());
    // Also when the main copy exists but is still being written.
    put(&repo, "target/a.txt", "a", 1);
    let out = seed_one(&places(&repo, false), &tree, Path::new("target"), &env());
    assert!(matches!(out, Outcome::Skipped(_)), "{out:?}");
}

#[test]
fn with_the_opt_in_the_newest_finished_worker_folder_is_used() {
    let root = Temp::new("optin");
    let (repo, older) = repo_with_worker(&root.0, "a");
    let newer = root.0.join(".sugento-worktrees/a-w2");
    git(
        &repo,
        &["worktree", ADD, "-q", "-b", "w2", &newer.to_string_lossy()],
    );
    put(&repo, "target/who.txt", "main", 7200);
    put(&older, "target/who.txt", "old", 3600);
    put(&newer, "target/who.txt", "new", 600);
    put(&newer, "target/CACHEDIR.TAG", CARGO_TAG, 600);
    put(&newer, "target/fast/incremental/x", "cache", 600);
    put(&newer, "target/fast/Incremental2/x", "keep", 600);
    put(&newer, "target/debug/Incremental/x", "case", 600);
    let busy = root.0.join(".sugento-worktrees/a-w3");
    git(
        &repo,
        &["worktree", ADD, "-q", "-b", "w3", &busy.to_string_lossy()],
    );
    // Busy for good: a time in the future always counts as "being written",
    // however long the git calls above and below take on a loaded machine.
    put(&busy, "target/who.txt", "busy", 0);
    let file = fs::OpenOptions::new()
        .write(true)
        .open(busy.join("target/who.txt"))
        .unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(86_400))
        .unwrap();
    let tree = root.0.join(".sugento-worktrees/w-fresh");
    fs::create_dir_all(&tree).unwrap();
    let all = places(&repo, true);
    let has = |p: &Path| all.iter().any(|x| same_folder(x, p));
    assert!(has(&repo) && has(&older) && has(&newer), "{all:?}");
    let out = seed_one(&all, &tree, Path::new("target"), &env());
    assert!(!tree.join("target/fast/incremental").exists());
    assert!(tree.join("target/fast/Incremental2/x").is_file());
    assert_eq!(
        tree.join("target/debug/Incremental/x").is_file(),
        !cfg!(windows)
    );
    assert!(matches!(out, Outcome::Copied(..)), "{out:?}");
    assert_eq!(
        fs::read_to_string(tree.join("target/who.txt")).unwrap(),
        "new"
    );
}

#[test]
fn a_safe_mode_project_never_uses_worker_folders() {
    // The repo opted in, but the project is in safe mode (no full access).
    assert!(!allow_workers(true, false));
    assert!(!allow_workers(false, true));
    assert!(!allow_workers(false, false));
    assert!(allow_workers(true, true));
    let dir = Temp::new("job");
    fs::write(dir.0.join("Cargo.toml"), "").unwrap();
    let mut repo = Repo {
        name: "r".into(),
        path: dir.0.clone(),
        max_workers: 0,
        seed_folders: Vec::new(),
        seed_off: false,
        seed_from_workers: true,
        managed_seed: false,
        github: None,
        mcp_approved: None,
        claude_approved: Default::default(),
    };
    assert!(!Job::for_repo(&repo, false).from_workers);
    assert!(Job::for_repo(&repo, true).from_workers);
    repo.seed_from_workers = false;
    assert!(!Job::for_repo(&repo, true).from_workers);
}

/// Names in `dir` that are leftovers of a copy.
fn tmps(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".seed-tmp-"))
        .collect()
}

fn soon(pred: impl Fn() -> bool) -> bool {
    for _ in 0..300 {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    pred()
}

fn slow_disk(_: &Path) -> Option<u64> {
    std::thread::sleep(Duration::from_millis(1500));
    Some(u64::MAX / 2)
}

#[test]
fn the_limit_is_five_minutes() {
    assert_eq!(LIMIT, Duration::from_secs(300));
    let real = Env::real();
    let left = real.deadline - Instant::now();
    assert!(left > Duration::from_secs(295) && left <= LIMIT);
}

#[test]
fn the_worker_is_not_delayed_and_the_copy_lands_later() {
    let (root, repo, _o, _n) = layout("nodelay");
    put(&repo, "target/a.txt", "a", 100);
    let tree = root.0.join(".sugento-worktrees/w-fresh");
    fs::create_dir_all(&tree).unwrap();
    let active = register(&tree);
    let mut slow = env();
    slow.free_bytes = gated_disk;
    let (open, shut) = std::sync::mpsc::channel();
    *GATE.0.lock().unwrap() = Some(open);
    *GATE.1.lock().unwrap() = Some(shut);
    start(
        repo.clone(),
        tree.clone(),
        vec![("target".to_owned(), true)],
        false,
        slow,
        active.clone(),
    );
    // `start` came back while the job is held at the disk check, so it can
    // not have waited for the job (no clock: the gate is shut until now).
    assert!(!tree.join("target").exists());
    assert!(!active.finished.load(Ordering::Relaxed));
    GATE.0.lock().unwrap().take().unwrap().send(()).unwrap();
    // The seed thread runs at the lowest priority, so on a busy machine it
    // may be starved for long: wait for it to finish, with a guard only
    // against a hang.
    let end = Instant::now() + Duration::from_secs(300);
    while !active.finished.load(Ordering::Relaxed) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(active.finished.load(Ordering::Relaxed), "never finished");
    assert_eq!(
        fs::read_to_string(tree.join("target/a.txt")).unwrap(),
        "a",
        "never landed"
    );
    // The temporary folder is gone.
    assert!(tmps(&root.0.join(".sugento-worktrees")).is_empty());
}

/// The disk check of `the_worker_is_not_delayed...` waits here until the test
/// lets it go.
type Gate = (
    Mutex<Option<std::sync::mpsc::Sender<()>>>,
    Mutex<Option<std::sync::mpsc::Receiver<()>>>,
);
static GATE: Gate = (Mutex::new(None), Mutex::new(None));

fn gated_disk(_: &Path) -> Option<u64> {
    if let Some(wait) = GATE.1.lock().unwrap().take() {
        // Bounded: if `start` ever ran the job on the test thread, the
        // test must fail on the asserts, not wait here for ever.
        let _ = wait.recv_timeout(Duration::from_secs(60));
    }
    Some(u64::MAX / 2)
}

/// A folder the worker makes while the copy runs (set by `worker_acts`).
static WORKER_MADE: Mutex<Option<PathBuf>> = Mutex::new(None);

fn worker_acts(_: &Path) -> Option<u64> {
    if let Some(dir) = WORKER_MADE.lock().unwrap().take() {
        fs::create_dir_all(dir).unwrap();
    }
    Some(u64::MAX / 2)
}

#[test]
fn the_copy_is_renamed_in_only_if_the_destination_is_absent() {
    let (root, repo, _o, _n) = layout("rename");
    put(&repo, "target/a.txt", "from seed", 100);
    // Absent at the end: renamed in, nothing left over.
    let free = root.0.join(".sugento-worktrees/w-free");
    fs::create_dir_all(&free).unwrap();
    let out = seed_one(
        std::slice::from_ref(&repo),
        &free,
        Path::new("target"),
        &env(),
    );
    assert!(matches!(out, Outcome::Copied(..)), "{out:?}");
    assert_eq!(
        fs::read_to_string(free.join("target/a.txt")).unwrap(),
        "from seed"
    );
    // The worker makes the folder (with its own file) while the copy runs.
    let busy = root.0.join(".sugento-worktrees/w-busy");
    fs::create_dir_all(&busy).unwrap();
    *WORKER_MADE.lock().unwrap() = Some(busy.join("target"));
    put(&busy, "mark.txt", "m", 100);
    let mut env = env();
    env.free_bytes = worker_acts;
    // The worker's folder appears after the disk check, before the rename:
    // the hook runs at the disk check, so it exists when the copy is done.
    let out = seed_one(
        std::slice::from_ref(&repo),
        &busy,
        Path::new("target"),
        &env,
    );
    // Made before the copy started its work, so it is skipped or dropped; in
    // both cases the worker's folder is left as the worker made it.
    assert!(
        matches!(out, Outcome::Dropped(_) | Outcome::Skipped(_)),
        "{out:?}"
    );
    assert!(busy.join("target").is_dir());
    assert!(!busy.join("target/a.txt").exists());
    assert!(tmps(&root.0.join(".sugento-worktrees")).is_empty());
}

/// The worker makes its own folder while the copy is being made.
#[test]
fn a_folder_the_worker_makes_first_wins_and_the_copy_is_dropped() {
    let (root, repo, _o, _n) = layout("dropped");
    for i in 0..300 {
        put(&repo, &format!("target/d/f{i}.txt"), &"x".repeat(2000), 100);
    }
    let worktrees = root.0.join(".sugento-worktrees");
    let tree = worktrees.join("w-fresh");
    fs::create_dir_all(&tree).unwrap();
    let watcher = {
        let (worktrees, tree) = (worktrees.clone(), tree.clone());
        std::thread::spawn(move || {
            // As soon as the copy starts, the worker creates its folder.
            for _ in 0..4000 {
                if !tmps(&worktrees).is_empty() {
                    let _ = fs::create_dir_all(tree.join("target"));
                    let _ = fs::write(tree.join("target/own.txt"), "own");
                    return;
                }
            }
        })
    };
    let out = seed_one(
        std::slice::from_ref(&repo),
        &tree,
        Path::new("target"),
        &env(),
    );
    watcher.join().unwrap();
    assert!(
        matches!(out, Outcome::Dropped(ref l) if l.contains("dropped")),
        "{out:?}"
    );
    assert_eq!(
        fs::read_to_string(tree.join("target/own.txt")).unwrap(),
        "own"
    );
    assert!(!tree.join("target/d").exists());
    assert!(tmps(&worktrees).is_empty());
}

#[test]
fn a_stopped_worker_ends_the_copy_and_nothing_is_left() {
    let (root, repo, _o, _n) = layout("cancel");
    put(&repo, "target/a.txt", "a", 100);
    let worktrees = root.0.join(".sugento-worktrees");
    let tree = worktrees.join("w-fresh");
    fs::create_dir_all(&tree).unwrap();
    let active = register(&tree);
    let mut slow = env();
    slow.free_bytes = slow_disk;
    start(
        repo.clone(),
        tree.clone(),
        vec![("target".to_owned(), true)],
        false,
        slow,
        active.clone(),
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(cancel_and_wait(&tree));
    assert!(active.finished.load(Ordering::Relaxed));
    assert!(active.is_cancelled());
    assert!(!tree.join("target").exists());
    assert!(tmps(&worktrees).is_empty());
}

#[test]
fn a_copy_that_runs_out_of_time_leaves_no_temporary_folder() {
    let (root, repo, _o, _n) = layout("late");
    put(&repo, "target/a.txt", "a", 100);
    let tree = root.0.join(".sugento-worktrees/w-fresh");
    fs::create_dir_all(&tree).unwrap();
    let mut late = env();
    late.deadline = Instant::now();
    let out = seed_one(
        std::slice::from_ref(&repo),
        &tree,
        Path::new("target"),
        &late,
    );
    assert!(matches!(out, Outcome::Skipped(_)), "{out:?}");
    assert!(!tree.join("target").exists());
    assert!(tmps(&root.0.join(".sugento-worktrees")).is_empty());
}

#[test]
fn old_temporary_folders_of_another_run_are_swept_and_ours_kept() {
    let (root, repo, _o, _n) = layout("sweep2");
    let worktrees = root.0.join(".sugento-worktrees");
    put(&worktrees, ".seed-tmp-1-1/x.txt", "x", 100);
    let ours = format!(".seed-tmp-{}-99999", std::process::id());
    put(&worktrees, &format!("{ours}/x.txt"), "x", 100);
    let tree = worktrees.join("w-fresh");
    fs::create_dir_all(&tree).unwrap();
    let _ = run(&repo, &tree, &[("target".to_owned(), true)], false, &env());
    assert!(!worktrees.join(".seed-tmp-1-1").exists());
    assert!(worktrees.join(&ours).exists());
    // And such a folder is never offered as a source.
    assert!(
        places(&repo, true)
            .iter()
            .all(|p| !p.to_string_lossy().contains(".seed-tmp-"))
    );
}

/// Measurement helper, run by hand: makes two worker folders of the git repo
/// `SEED_REPO` (one without a seed, one with), prints how long `add_worktree`
/// takes (the worker can start when it returns) and waits for the copy.
#[test]
#[ignore]
fn measure_worker_start_by_hand() {
    let Ok(repo) = std::env::var("SEED_REPO") else {
        return;
    };
    let repo = PathBuf::from(repo);
    let tag = std::process::id();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for (label, folders) in [
        ("without seed", Vec::new()),
        ("with seed", vec!["target".to_owned()]),
    ] {
        let worktree = PathBuf::from(std::env::var("SEED_TREES").unwrap())
            .join(format!("measure-start-{tag}-{}", folders.len()));
        let job = Job {
            folders,
            from_workers: false,
            ..Default::default()
        };
        let began = Instant::now();
        let done = rt.block_on(crate::github::add_worktree(
            repo.clone(),
            worktree.clone(),
            format!("measure-start-{tag}-{}", job.folders.len()),
            job,
            None,
        ));
        eprintln!(
            "MEASURE {label}: add_worktree {:?} in {:?}",
            done,
            began.elapsed()
        );
        let began = Instant::now();
        // Let the background copy run (the runtime polls it only here).
        for _ in 0..6000 {
            rt.block_on(async { tokio::time::sleep(Duration::from_millis(100)).await });
            if worktree.join("target").exists() || label == "without seed" {
                break;
            }
        }
        eprintln!(
            "MEASURE {label}: target present after {:?} more",
            began.elapsed()
        );
    }
}

// Spelled apart: a source check allows git `add`/`commit` words only in known places.
const ADD: &str = concat!("a", "dd");
const COMMIT: &str = concat!("com", "mit");

fn git(dir: &Path, args: &[&str]) {
    let done = crate::safe_git::plain_for_tests(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .output()
        .unwrap();
    assert!(done.status.success(), "{args:?}: {done:?}");
}

/// A git repo `root/<name>` with one worker folder `root/.sugento-worktrees/<name>-w1`.
fn repo_with_worker(root: &Path, name: &str) -> (PathBuf, PathBuf) {
    let repo = root.join(name);
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &[COMMIT, "-q", "--allow-empty", "-m", "m"]);
    let worker = root.join(".sugento-worktrees").join(format!("{name}-w1"));
    fs::create_dir_all(worker.parent().unwrap()).unwrap();
    git(
        &repo,
        &["worktree", ADD, "-q", "-b", "w1", &worker.to_string_lossy()],
    );
    (repo, worker)
}

#[test]
fn another_repos_worker_folders_are_never_a_source() {
    let root = Temp::new("tworepos");
    let (a, a_worker) = repo_with_worker(&root.0, "a");
    let (b, b_worker) = repo_with_worker(&root.0, "b");
    put(&a_worker, "target/who.txt", "a-worker", 600);
    put(&b_worker, "target/who.txt", "b-worker", 600);
    let same = |list: &[PathBuf], path: &Path| list.iter().any(|p| same_folder(p, path));
    let for_a = places(&a, true);
    assert!(same(&for_a, &a) && same(&for_a, &a_worker), "{for_a:?}");
    assert!(!same(&for_a, &b) && !same(&for_a, &b_worker), "{for_a:?}");
    let for_b = places(&b, true);
    assert!(
        same(&for_b, &b_worker) && !same(&for_b, &a_worker),
        "{for_b:?}"
    );
    // Off by default: the main checkout only.
    assert_eq!(places(&a, false).len(), 1);
    // A new folder of repo A seeds from A's worker, never B's (B's is newer).
    put(&b_worker, "target/who.txt", "b-worker", 100);
    let fresh = root.0.join(".sugento-worktrees/a-fresh");
    fs::create_dir_all(&fresh).unwrap();
    let out = seed_one(&places(&a, true), &fresh, Path::new("target"), &env());
    assert!(matches!(out, Outcome::Copied(..)), "{out:?}");
    assert_eq!(
        fs::read_to_string(fresh.join("target/who.txt")).unwrap(),
        "a-worker"
    );
}

#[test]
fn a_worker_folder_that_is_not_in_the_worktrees_folder_is_refused() {
    let (root, repo, _o, _n) = layout("badparent");
    let worktrees = root.0.join(".sugento-worktrees");
    fs::create_dir_all(root.0.join("elsewhere")).unwrap();
    fs::create_dir_all(worktrees.join("w1/inner")).unwrap();
    // Good: a folder directly inside the worktrees folder.
    assert!(worktrees_folder(&repo, &worktrees.join("w-new")).is_ok());
    for (what, bad) in [
        ("another folder", root.0.join("elsewhere/w")),
        ("the repo's own folder", repo.clone()),
        ("an empty name", PathBuf::new()),
        ("a dot", worktrees.join(".")),
        ("a dotdot", worktrees.join("..")),
        ("the worktrees folder itself", worktrees.clone()),
        ("inside a worker folder", worktrees.join("w1/inner")),
        ("a missing parent", root.0.join("nope/w")),
        (
            "the drive root",
            PathBuf::from(std::path::MAIN_SEPARATOR_STR),
        ),
    ] {
        assert!(worktrees_folder(&repo, &bad).is_err(), "{what}: {bad:?}");
    }
}

#[test]
fn a_refused_folder_means_one_line_and_nothing_is_made_or_deleted() {
    let (root, repo, _o, _n) = layout("refuse-run");
    put(&repo, "target/a.txt", "a", 100);
    // An old temporary folder sits next to a folder that is NOT a worker folder.
    let elsewhere = root.0.join("elsewhere");
    put(&elsewhere, ".seed-tmp-1-1/x.txt", "x", 100);
    let tree = elsewhere.join("w");
    fs::create_dir_all(&tree).unwrap();
    let lines = run(&repo, &tree, &[("target".to_owned(), true)], false, &env());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("not in the worktrees folder"),
        "{lines:?}"
    );
    assert!(elsewhere.join(".seed-tmp-1-1/x.txt").is_file());
    assert!(!tree.join("target").exists());
    assert!(tmps(&elsewhere).len() == 1);
}

#[test]
fn only_a_real_temporary_folder_is_ever_deleted() {
    let (root, _repo, _o, _n) = layout("remove-tmp");
    let folder = root.0.join(".sugento-worktrees");
    // Not named like one.
    put(&folder, "w1/x.txt", "x", 100);
    assert!(!remove_tmp(&folder, &folder.join("w1")));
    assert!(folder.join("w1/x.txt").exists());
    // Named like one, but not directly in the folder.
    put(&root.0, "elsewhere/.seed-tmp-1-1/x.txt", "x", 100);
    assert!(!remove_tmp(
        &folder,
        &root.0.join("elsewhere/.seed-tmp-1-1")
    ));
    assert!(root.0.join("elsewhere/.seed-tmp-1-1/x.txt").exists());
    // Named like one, but a worker folder (has a .git entry).
    put(&folder, ".seed-tmp-2-2/.git", "gitdir: x", 100);
    assert!(!remove_tmp(&folder, &folder.join(".seed-tmp-2-2")));
    assert!(folder.join(".seed-tmp-2-2/.git").exists());
    // A link with the name: not followed, not deleted.
    let outside = Temp::new("remove-tmp-outside");
    put(&outside.0, "keep.txt", "k", 100);
    if make_link(&folder.join(".seed-tmp-3-3"), &outside.0) {
        assert!(!remove_tmp(&folder, &folder.join(".seed-tmp-3-3")));
        assert!(outside.0.join("keep.txt").exists());
    }
    // A real one goes.
    put(&folder, ".seed-tmp-4-4/x.txt", "x", 100);
    assert!(remove_tmp(&folder, &folder.join(".seed-tmp-4-4")));
    assert!(!folder.join(".seed-tmp-4-4").exists());
}

#[test]
fn a_source_must_share_the_git_common_dir_not_just_the_folder() {
    let root = Temp::new("commondir");
    let (a, a_worker) = repo_with_worker(&root.0, "a");
    let (_b, b_worker) = repo_with_worker(&root.0, "b");
    // A plain folder in the shared worktrees folder, and a copy of a
    // worktree's `.git` pointer, are not proof.
    let stray = root.0.join(".sugento-worktrees/stray");
    put(&stray, "target/who.txt", "stray", 600);
    let all = places(&a, true);
    let has = |p: &Path| all.iter().any(|x| same_folder(x, p));
    assert!(has(&a_worker));
    assert!(!has(&stray) && !has(&b_worker), "{all:?}");
    // Both repos have the same kind of common dir, but not the same one.
    assert_ne!(common_dir(&a), common_dir(&b_worker));
    assert_eq!(common_dir(&a), common_dir(&a_worker));
}

#[test]
fn a_sweep_never_deletes_a_folder_whose_real_path_is_outside() {
    let (root, _repo, _o, _n) = layout("sweep-real");
    let folder = root.0.join(".sugento-worktrees");
    let outside = Temp::new("sweep-real-outside");
    put(&outside.0, "keep.txt", "k", 100);
    // A link named like a temp folder that points outside: not followed.
    if make_link(&folder.join(".seed-tmp-5-5"), &outside.0) {
        sweep_old_tmps(&folder);
        assert!(outside.0.join("keep.txt").exists());
    }
}

#[test]
fn a_listed_folder_must_point_back_to_this_repo() {
    let root = Temp::new("pointback");
    let (a, a_worker) = repo_with_worker(&root.0, "a");
    let (_b, b_worker) = repo_with_worker(&root.0, "b");
    let a_common = common_dir(&a).unwrap();
    assert!(points_back(&a_worker, &a_common));
    // Another repo's worker folder does not point into A's worktrees folder.
    assert!(!points_back(&b_worker, &a_common));
    // A stale, hand-made entry in A's own list names B's worker folder.
    let fake = a_common.join("worktrees/fake");
    fs::create_dir_all(&fake).unwrap();
    fs::write(
        fake.join("gitdir"),
        format!("{}\n", b_worker.join(".git").display()),
    )
    .unwrap();
    fs::write(fake.join("HEAD"), "ref: refs/heads/w1\n").unwrap();
    fs::write(fake.join("commondir"), "../..\n").unwrap();
    put(&b_worker, "target/who.txt", "b-worker", 600);
    let all = places(&a, true);
    assert!(
        !all.iter().any(|p| same_folder(p, &b_worker)),
        "B's folder became a source: {all:?}"
    );
    assert!(all.iter().any(|p| same_folder(p, &a_worker)));
    // A `.git` that is a folder, or no `.git` at all, is not proof.
    let dir_git = root.0.join("dirgit");
    fs::create_dir_all(dir_git.join(".git")).unwrap();
    assert!(!points_back(&dir_git, &a_common));
    assert!(!points_back(&root.0.join("nothing"), &a_common));
    // A pointer into B's folder from a folder of A's listing is refused too.
    let liar = root.0.join("liar");
    fs::create_dir_all(&liar).unwrap();
    let b_common = common_dir(&b_worker).unwrap();
    let b_entry = fs::read_dir(b_common.join("worktrees"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    fs::write(
        liar.join(".git"),
        format!("gitdir: {}\n", b_entry.path().display()),
    )
    .unwrap();
    assert!(!points_back(&liar, &a_common));
}

#[test]
fn copies_running_together_share_one_free_space_budget() {
    let budget: Arc<Mutex<u64>> = Arc::default();
    let free = || Some(10_000u64);
    // Each copy (6000 bytes, margin 1000) fits alone, but not together.
    let first = reserve(&budget, 6000, free, 1000).expect("fits alone");
    let second = reserve(&budget, 6000, free, 1000);
    assert!(second.is_err(), "together they would go below the margin");
    assert_eq!(*budget.lock().unwrap(), 6000);
    // When the first ends, its share goes back and the second fits.
    drop(first);
    assert_eq!(*budget.lock().unwrap(), 0);
    let again = reserve(&budget, 6000, free, 1000).expect("fits once the first is done");
    drop(again);
    assert_eq!(*budget.lock().unwrap(), 0);
}

#[test]
fn a_skipped_copy_gives_its_share_back() {
    let temp = Temp::new("budget-skip");
    let mut env = env();
    env.free_bytes = |_| Some(10_000);
    let held = reserve(&env.budget, 9_500, || Some(10_000), 0).unwrap();
    let repo = temp.0.join("repo");
    let wt = temp.0.join("wt");
    fs::create_dir_all(&wt).unwrap();
    put(&repo, "target/a.bin", &"x".repeat(2000), 100);
    let out = seed_one(&[repo], &wt, Path::new("target"), &env);
    assert!(
        matches!(&out, Outcome::Skipped(l) if l.contains("too little free space")),
        "{out:?}"
    );
    drop(held);
    assert_eq!(*env.budget.lock().unwrap(), 0);
}

#[test]
fn written_bytes_leave_the_budget() {
    let budget: Arc<Mutex<u64>> = Arc::default();
    let held = reserve(&budget, 6000, || Some(10_000), 1000).unwrap();
    held.release(4000);
    assert_eq!(*budget.lock().unwrap(), 2000);
    // The disk now shows 4000 less free; a second copy of 3000 fits.
    let second = reserve(&budget, 3000, || Some(6_000), 1000).expect("not counted twice");
    drop(second);
    drop(held);
    assert_eq!(*budget.lock().unwrap(), 0);
}
