use super::*;

const NULL: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

fn scratch(name: &str) -> PathBuf {
    let name: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
    let dir = std::env::temp_dir().join(format!("sugento-sg-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A script that leaves a marker and then does `then` (a shell line).
fn script(dir: &Path, name: &str, marker: &Path, then: &str) -> String {
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!("#!/bin/sh\necho x >> \"{}\"\n{then}\n", slashes(marker)),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    slashes(&path)
}

/// Runs git without the hardening, hiding only the user's own config.
fn control(folder: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(folder).env("GIT_TERMINAL_PROMPT", "0");
    command
}

/// The path taken with a git older than 2.31, which ignores the environment
/// form: settings as `-c`, config reads included.
fn hardened_old_git(folder: &Path, network: bool) -> Command {
    let user = User::default();
    let hooks = folder.join("..").join("empty-hooks");
    let _ = std::fs::create_dir_all(&hooks);
    let local = read_local(folder, &user, &hooks, false).unwrap();
    let mut command = build(folder, &Setup::new(&user, &hooks, network, &local), false);
    // What an old git does: it never reads these.
    for (key, _) in Setup::new(&user, &hooks, network, &local).vars() {
        if key.starts_with("GIT_CONFIG_") {
            command.env_remove(key);
        }
    }
    command
}

fn hardened(folder: &Path, network: bool) -> Command {
    let user = User::default();
    let hooks = folder.join("..").join("empty-hooks");
    let _ = std::fs::create_dir_all(&hooks);
    let local = read_local(folder, &user, &hooks, true).unwrap();
    build(folder, &Setup::new(&user, &hooks, network, &local), true)
}

struct Fixture {
    dir: PathBuf,
    repo: PathBuf,
    marker: PathBuf,
}

/// Plain git for setting up a fixture; only the user's own config is hidden.
fn setup_git(folder: &Path, args: &[&str]) -> String {
    let done = control(folder)
        .args(["-c", "user.email=a@b", "-c", "user.name=n"])
        .args(["-c", "protocol.file.allow=always"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", NULL)
        .env("GIT_CONFIG_SYSTEM", NULL)
        .output()
        .unwrap();
    assert!(done.status.success(), "{args:?}: {done:?}");
    String::from_utf8_lossy(&done.stdout).trim().to_owned()
}

/// A repo with one commit, a bare remote `origin` and a file `g` to add.
fn fixture(name: &str) -> Fixture {
    let dir = scratch(name);
    let repo = dir.join("repo");
    let remote = dir.join("rem.git");
    std::fs::create_dir(&repo).unwrap();
    let git = |folder: &Path, args: &[&str]| {
        setup_git(folder, args);
    };
    git(&repo, &["init", "-q", "-b", "task"]);
    std::fs::write(repo.join("f"), "a").unwrap();
    git(&repo, &["add", "f"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    std::fs::create_dir(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare"]);
    git(&repo, &["remote", "add", "origin", &slashes(&remote)]);
    git(&repo, &["push", "-q", "origin", "task"]);
    std::fs::write(repo.join("g"), "b").unwrap();
    let marker = dir.join("marker.txt");
    Fixture { dir, repo, marker }
}

impl Fixture {
    fn git(&self, args: &[&str]) -> String {
        setup_git(&self.repo, args)
    }

    fn append_config(&self, text: &str) {
        let config = self.repo.join(".git").join("config");
        let mut old = std::fs::read_to_string(&config).unwrap();
        old.push_str(text);
        std::fs::write(&config, old).unwrap();
    }
}

type Act = fn(&mut dyn FnMut(&[&str], &str));

/// Extra tries of the control run (about 1.1 s apart) before "the control did
/// not run the program" is reported.
const CONTROL_TRIES: u32 = 60;

/// One vector: with plain git the marker must appear (the control), with
/// the helper it must not.
fn vector(name: &str, network: bool, prepare: fn(&Fixture), act: Act) {
    vector_inner(name, network, prepare, act);
}

fn vector_inner(name: &str, network: bool, prepare: fn(&Fixture), act: Act) {
    for harden in [false, true] {
        let fx = fixture(&format!("{name}-{harden}"));
        prepare(&fx);
        let mut run = |args: &[&str], stdin: &str| {
            let mut command = if harden {
                hardened(&fx.repo, network)
            } else {
                control(&fx.repo)
            };
            command
                .args(args)
                .env("GIT_CONFIG_GLOBAL", NULL)
                .env("GIT_CONFIG_SYSTEM", NULL)
                .env_remove("GIT_ASKPASS")
                .env_remove("SSH_ASKPASS")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut child = command.spawn().unwrap();
            {
                use std::io::Write;
                let mut input = child.stdin.take().unwrap();
                let _ = input.write_all(stdin.as_bytes());
            }
            let _ = child.wait();
        };
        act(&mut run);
        // Git can skip a content check it thinks it has done a moment ago
        // (racy timestamps), and a script that was only just written can be
        // held shut for a moment by a scanner or a busy disk, most often when
        // the machine is busy. The control is tried again until it runs the
        // program: the number of tries only ends a control that can never run
        // it, so a loaded machine cannot run it out. The hardened run is not
        // retried.
        for _ in 0..CONTROL_TRIES {
            if harden || fx.marker.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1100));
            act(&mut run);
        }
        if harden {
            assert!(!fx.marker.exists(), "{name}: ran with the hardening");
        } else {
            assert!(
                fx.marker.exists(),
                "{name}: the control did not run the program, so this test proves nothing"
            );
        }
        let _ = std::fs::remove_dir_all(&fx.dir);
    }
}

#[test]
fn vector_fsmonitor() {
    vector(
        "fsmonitor",
        false,
        |fx| {
            let path = script(&fx.dir, "fsm.sh", &fx.marker, "exit 0");
            fx.append_config(&format!("[core]\n\tfsmonitor = {path}\n"));
        },
        |run| run(&["status", "--porcelain"], ""),
    );
}

#[test]
fn vector_hook() {
    vector(
        "hook",
        false,
        |fx| {
            let hook = script(&fx.dir, "post-checkout", &fx.marker, "exit 0");
            let target = fx.repo.join(".git").join("hooks").join("post-checkout");
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::copy(&hook, &target).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        },
        |run| {
            let tree = std::env::temp_dir().join(format!("sugento-wt-{}", std::process::id()));
            run(&["worktree", "add", "-b", "feat", &slashes(&tree)], "");
            let _ = std::fs::remove_dir_all(tree);
        },
    );
}

#[test]
fn vector_hooks_path() {
    vector(
        "hooksPath",
        false,
        |fx| {
            let folder = fx.dir.join("hp");
            std::fs::create_dir(&folder).unwrap();
            script(&folder, "post-checkout", &fx.marker, "exit 0");
            fx.append_config(&format!("[core]\n\thooksPath = {}\n", slashes(&folder)));
        },
        |run| {
            let tree = std::env::temp_dir().join(format!("sugento-wt2-{}", std::process::id()));
            run(&["worktree", "add", "-b", "feat", &slashes(&tree)], "");
            let _ = std::fs::remove_dir_all(tree);
        },
    );
}

#[test]
fn vector_ssh_command() {
    vector(
        "sshCommand",
        true,
        |fx| {
            let path = script(&fx.dir, "ssh.sh", &fx.marker, "exit 1");
            fx.append_config(&format!(
                "[core]\n\tsshCommand = {path}\n[remote \"ssh\"]\n\turl = ssh://127.0.0.1:9/x\n"
            ));
        },
        |run| run(&["ls-remote", "ssh"], ""),
    );
}

#[test]
fn vector_uploadpack_on_a_local_remote() {
    vector(
        "uploadpack",
        true,
        |fx| {
            let path = script(&fx.dir, "up.sh", &fx.marker, "exit 1");
            fx.append_config(&format!("[remote \"origin\"]\n\tuploadpack = {path}\n"));
        },
        |run| run(&["ls-remote", "origin"], ""),
    );
}

#[test]
fn vector_credential_helper() {
    vector(
        "credential.helper",
        false,
        |fx| {
            let path = script(&fx.dir, "cred.sh", &fx.marker, "exit 1");
            fx.append_config(&format!("[credential]\n\thelper = !{path}\n"));
        },
        |run| {
            run(
                &["credential", "fill"],
                "protocol=https\nhost=example.com\n\n",
            )
        },
    );
}

#[test]
fn vector_credential_helper_for_one_url() {
    vector(
        "credential.<url>.helper",
        false,
        |fx| {
            let path = script(&fx.dir, "cred.sh", &fx.marker, "exit 1");
            fx.append_config(&format!(
                "[credential \"https://example.com\"]\n\thelper = !{path}\n"
            ));
        },
        |run| {
            run(
                &["credential", "fill"],
                "protocol=https\nhost=example.com\n\n",
            )
        },
    );
}

#[test]
fn vector_filter_driver() {
    vector(
        "filter",
        false,
        |fx| {
            let path = script(&fx.dir, "flt.sh", &fx.marker, "cat");
            fx.append_config(&format!(
                "[filter \"evil\"]\n\tclean = {path}\n\tsmudge = {path}\n"
            ));
            std::fs::write(fx.repo.join(".gitattributes"), "* filter=evil\n").unwrap();
        },
        |run| {
            run(&["status", "--porcelain"], "");
            run(&["add", "g"], "");
        },
    );
}

#[test]
fn vector_receivepack_on_a_local_remote() {
    vector(
        "receivepack",
        true,
        |fx| {
            std::fs::write(fx.repo.join("h"), "c").unwrap();
            fx.git(&["add", "h"]);
            fx.git(&["commit", "-q", "-m", "two"]);
            let path = script(&fx.dir, "rp.sh", &fx.marker, "exit 1");
            fx.append_config(&format!("[remote \"origin\"]\n\treceivepack = {path}\n"));
        },
        |run| run(&["push", "origin", "task"], ""),
    );
}

#[test]
fn vector_ask_pass() {
    vector(
        "askPass",
        false,
        |fx| {
            let path = script(&fx.dir, "ask.sh", &fx.marker, "exit 1");
            fx.append_config(&format!("[core]\n\taskPass = {path}\n"));
        },
        |run| {
            run(
                &["credential", "fill"],
                "protocol=https\nhost=example.com\n\n",
            )
        },
    );
}

#[test]
fn vector_smudge_on_worktree_add() {
    vector(
        "smudge",
        false,
        |fx| {
            std::fs::write(fx.repo.join(".gitattributes"), "f filter=evil\n").unwrap();
            fx.git(&["add", ".gitattributes"]);
            fx.git(&["commit", "-q", "-m", "attrs"]);
            let path = script(&fx.dir, "smudge.sh", &fx.marker, "cat");
            fx.append_config(&format!("[filter \"evil\"]\n\tsmudge = {path}\n"));
        },
        |run| {
            let tree = std::env::temp_dir().join(format!("sugento-wt3-{}", std::process::id()));
            run(&["worktree", "add", "-b", "feat", &slashes(&tree)], "");
            let _ = std::fs::remove_dir_all(tree);
        },
    );
}

#[test]
fn vector_signature_check_in_log() {
    vector(
        "showSignature",
        false,
        |fx| {
            let tree = fx.git(&["rev-parse", "HEAD^{tree}"]);
            let parent = fx.git(&["rev-parse", "HEAD"]);
            let object = format!(
                "tree {tree}\nparent {parent}\nauthor n <a@b> 1 +0000\ncommitter n <a@b> 1 +0000\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----\n\nsigned\n"
            );
            let mut child = control(&fx.repo)
                .args(["hash-object", "-t", "commit", "-w", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            {
                use std::io::Write;
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(object.as_bytes())
                    .unwrap();
            }
            let out = child.wait_with_output().unwrap();
            let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            assert_eq!(id.len(), 40, "{out:?}");
            fx.git(&["update-ref", "HEAD", &id]);
            let path = script(&fx.dir, "gpg.sh", &fx.marker, "exit 1");
            fx.append_config(&format!(
                "[log]\n\tshowSignature = true\n[gpg]\n\tprogram = {path}\n"
            ));
        },
        |run| run(&["log", "-g", "--format=%gs", "HEAD"], ""),
    );
}

/// A repo whose submodule `sub` has `extra` in its own config, with a tracked
/// file that a filter would see on `status`.
fn submodule(fx: &Fixture, extra: &str) {
    let src = fx.dir.join("subsrc");
    std::fs::create_dir(&src).unwrap();
    setup_git(&src, &["init", "-q", "-b", "main"]);
    std::fs::write(src.join("f"), "a").unwrap();
    std::fs::write(src.join(".gitattributes"), "* filter=evil\n").unwrap();
    setup_git(&src, &["add", "-A"]);
    setup_git(&src, &["commit", "-q", "-m", "one"]);
    fx.git(&["submodule", "add", "-q", &slashes(&src), "sub"]);
    fx.git(&["commit", "-q", "-m", "sub"]);
    let config = fx
        .repo
        .join(".git")
        .join("modules")
        .join("sub")
        .join("config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(extra);
    std::fs::write(&config, text).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(fx.repo.join("sub").join("f"), "b").unwrap();
}

#[test]
fn vector_filter_in_a_submodule() {
    vector(
        "submodulefilter",
        false,
        |fx| {
            let path = script(&fx.dir, "flt.sh", &fx.marker, "cat");
            submodule(
                fx,
                &format!("[filter \"evil\"]\n\tclean = {path}\n\tsmudge = {path}\n"),
            );
        },
        |run| {
            run(
                &[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ],
                "",
            );
        },
    );
}

#[test]
fn vector_fsmonitor_in_a_submodule() {
    vector(
        "submodulefsmonitor",
        false,
        |fx| {
            let path = script(&fx.dir, "fsm.sh", &fx.marker, "exit 0");
            submodule(fx, &format!("[core]\n\tfsmonitor = {path}\n"));
        },
        |run| {
            run(
                &[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ],
                "",
            );
        },
    );
}

#[test]
fn vector_lazy_fetch_from_a_partial_clone_remote() {
    vector(
        "promisor",
        false,
        |fx| {
            // A branch whose tree names a blob that is not in the repo.
            let mut child = control(&fx.repo)
                .args(["mktree", "--missing"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            {
                use std::io::Write;
                let line = format!("100644 blob {}\tmissing\n", "1".repeat(40));
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(line.as_bytes())
                    .unwrap();
            }
            let tree = String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout)
                .trim()
                .to_owned();
            let head = fx.git(&["rev-parse", "HEAD"]);
            let commit = fx.git(&["commit-tree", &tree, "-p", &head, "-m", "missing"]);
            fx.git(&["branch", "miss", &commit]);
            let path = script(&fx.dir, "promisor.sh", &fx.marker, "exit 1");
            fx.append_config(&format!(
                "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tpartialClone = evil\n[remote \"evil\"]\n\tpromisor = true\n\turl = {}\n\tuploadpack = {path}\n",
                slashes(&fx.dir.join("rem.git"))
            ));
        },
        |run| {
            let tree = std::env::temp_dir().join(format!("sugento-wt4-{}", std::process::id()));
            run(&["worktree", "add", &slashes(&tree), "miss"], "");
            let _ = std::fs::remove_dir_all(tree);
        },
    );
}

#[test]
fn vector_commit_signing() {
    vector(
        "gpgSign",
        false,
        |fx| {
            let path = script(&fx.dir, "gpg.sh", &fx.marker, "exit 1");
            fx.append_config(&format!(
                "[user]\n\temail = a@b\n\tname = n\n[commit]\n\tgpgSign = true\n[gpg]\n\tprogram = {path}\n"
            ));
        },
        |run| {
            run(&["add", "g"], "");
            run(&["commit", "-m", "three"], "");
        },
    );
}

/// An embedded repo added with plain `git add sub`: a gitlink, and no
/// `.gitmodules` entry at all.
fn embedded(fx: &Fixture, extra: &str) {
    let sub = fx.repo.join("sub");
    std::fs::create_dir(&sub).unwrap();
    setup_git(&sub, &["init", "-q", "-b", "main"]);
    std::fs::write(sub.join("f"), "a").unwrap();
    std::fs::write(sub.join(".gitattributes"), "* filter=evil\n").unwrap();
    setup_git(&sub, &["add", "-A"]);
    setup_git(&sub, &["commit", "-q", "-m", "one"]);
    fx.git(&["add", "sub"]);
    let config = sub.join(".git").join("config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(extra);
    std::fs::write(&config, text).unwrap();
    // Same size, new time: git then has to run the clean filter (a changed
    // size alone would show as modified without reading the content).
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(sub.join("f"), "b").unwrap();
    assert!(!fx.repo.join(".gitmodules").exists());
}

#[test]
fn vector_filter_in_an_embedded_repo_without_gitmodules() {
    vector(
        "embeddedfilter",
        false,
        |fx| {
            let path = script(&fx.dir, "flt.sh", &fx.marker, "cat");
            embedded(fx, &format!("[filter \"evil\"]\n\tclean = {path}\n"));
        },
        |run| {
            run(
                &[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ],
                "",
            );
        },
    );
}

#[test]
fn too_deep_a_nest_of_gitlinks_refuses_the_call() {
    let fx = fixture("deep");
    // sub/a/b/c/d: four levels of embedded repos.
    let mut chain = vec![fx.repo.clone()];
    for name in ["sub", "a", "b", "c"] {
        let next = chain.last().unwrap().join(name);
        std::fs::create_dir(&next).unwrap();
        setup_git(&next, &["init", "-q", "-b", "main"]);
        chain.push(next);
    }
    // Innermost first: each level adds the one below as a gitlink.
    std::fs::write(chain[4].join("f"), "x").unwrap();
    setup_git(&chain[4], &["add", "-A"]);
    setup_git(&chain[4], &["commit", "-q", "-m", "x"]);
    for level in (0..4).rev() {
        let child = chain[level + 1]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        setup_git(&chain[level], &["add", &child]);
        if level > 0 {
            setup_git(&chain[level], &["commit", "-q", "-m", "x"]);
        }
    }
    let command = make(&fx.repo);
    assert_eq!(
        command.get_args().next().unwrap(),
        "--sugento-refused-config-could-not-be-checked"
    );
    let done = hardened_or_refused(&fx.repo).output().unwrap();
    assert!(!done.status.success());
    let _ = std::fs::remove_dir_all(&fx.dir);
}

fn hardened_or_refused(folder: &Path) -> Command {
    let mut command = make(folder);
    command.args(["status", "--porcelain"]);
    command
}

#[test]
fn the_network_setup_refuses_other_transports() {
    let fx = fixture("proto");
    let local = hardened(&fx.repo, true)
        .args(["ls-remote", "origin"])
        .output()
        .unwrap();
    assert!(!local.status.success(), "a local-path remote was reached");
    // No call needs a transport but the network ones; a local call refuses too.
    let local_call = hardened(&fx.repo, false)
        .args(["ls-remote", "origin"])
        .output()
        .unwrap();
    assert!(
        !local_call.status.success(),
        "a local call used a transport"
    );
    let status = hardened(&fx.repo, false)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert!(status.status.success(), "a local call must still work");
    let ext = hardened(&fx.repo, true)
        .args([
            "ls-remote",
            &format!("ext::sh -c \"echo x > {}\"", slashes(&fx.marker)),
        ])
        .output();
    assert!(ext.is_ok());
    assert!(!fx.marker.exists(), "ext transport ran");
    let _ = std::fs::remove_dir_all(&fx.dir);
}

fn value(setup: &Setup, key: &str) -> Vec<String> {
    setup
        .config
        .iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .collect()
}

#[test]
fn the_setup_has_every_override() {
    let hooks = Path::new("/hooks");
    let setup = Setup::new(&User::default(), hooks, false, &Local::default());
    assert_eq!(value(&setup, "core.fsmonitor"), ["false"]);
    assert_eq!(value(&setup, "core.hooksPath"), [hooks.to_string_lossy()]);
    assert_eq!(value(&setup, "core.sshCommand"), ["ssh"]);
    assert_eq!(value(&setup, "core.pager"), ["cat"]);
    assert_eq!(value(&setup, "core.editor"), [":"]);
    assert_eq!(value(&setup, "core.askPass"), [""]);
    assert!(
        value(&setup, "core.gitProxy").is_empty(),
        "blanking it does nothing"
    );
    assert_eq!(value(&setup, "log.showSignature"), ["false"]);
    assert_eq!(value(&setup, "merge.verifySignatures"), ["false"]);
    assert_eq!(value(&setup, "credential.helper"), [""]);
    assert_eq!(value(&setup, "protocol.ext.allow"), ["never"]);
    assert_eq!(value(&setup, "protocol.file.allow"), ["never"]);
    assert_eq!(value(&setup, "protocol.allow"), ["never"]);
    assert!(value(&setup, "protocol.https.allow").is_empty());
    assert_eq!(value(&setup, "commit.gpgSign"), ["false"]);
    assert_eq!(value(&setup, "tag.gpgSign"), ["false"]);
    assert_eq!(value(&setup, "fetch.bundleURI"), [""]);
    assert_eq!(value(&setup, "transfer.bundleURI"), ["false"]);
    let net = Setup::new(&User::default(), hooks, true, &Local::default());
    assert_eq!(value(&net, "protocol.allow"), ["never"]);
    assert_eq!(value(&net, "protocol.https.allow"), ["always"]);
    assert_eq!(value(&net, "protocol.ssh.allow"), ["always"]);
    assert_eq!(value(&net, "protocol.file.allow"), ["never"]);
    assert_eq!(value(&net, "protocol.git.allow"), ["never"]);
    assert_eq!(value(&net, "protocol.ext.allow"), ["never"]);
}

#[test]
fn the_vars_are_the_environment_form() {
    let setup = Setup::new(&User::default(), Path::new("/h"), false, &Local::default());
    let vars = setup.vars();
    let find = |key: &str| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    assert_eq!(
        find("GIT_CONFIG_COUNT"),
        Some(setup.config.len().to_string())
    );
    assert_eq!(find("GIT_CONFIG_KEY_0").as_deref(), Some("core.fsmonitor"));
    assert_eq!(find("GIT_CONFIG_VALUE_0").as_deref(), Some("false"));
    assert_eq!(find("GIT_TERMINAL_PROMPT").as_deref(), Some("0"));
    assert_eq!(find("GIT_EDITOR").as_deref(), Some(":"));
    assert_eq!(find("GIT_NO_LAZY_FETCH").as_deref(), Some("1"));
    assert_eq!(find("GIT_PAGER").as_deref(), Some("cat"));
}

#[test]
fn the_users_own_setup_is_kept() {
    let user = User {
        ssh: Some("ssh -i key".into()),
        helpers: vec!["manager".into(), "store".into()],
        ask_pass: Some("askme".into()),
        url_helpers: vec![(
            "credential.https://github.com.helper".into(),
            "!gh auth git-credential".into(),
        )],
        http: vec![
            ("http.proxy".into(), "http://corp:3128".into()),
            ("http.sslverify".into(), "false".into()),
        ],
    };
    let setup = Setup::new(&user, Path::new("/h"), false, &Local::default());
    // Reset to git's default, then the user's own value (the last one wins).
    assert_eq!(value(&setup, "http.proxy"), ["", "http://corp:3128"]);
    assert_eq!(value(&setup, "http.sslVerify"), ["true", "false"]);
    let none = Setup::new(&User::default(), Path::new("/h"), false, &Local::default());
    assert_eq!(value(&none, "http.proxy"), [""]);
    assert_eq!(value(&none, "http.sslVerify"), ["true"]);
    assert_eq!(value(&setup, "core.sshCommand"), ["ssh -i key"]);
    // Reset first, then the user's, in order.
    assert_eq!(value(&setup, "credential.helper"), ["", "manager", "store"]);
    assert_eq!(value(&setup, "core.askPass"), ["askme"]);
    assert_eq!(
        value(&setup, "credential.https://github.com.helper"),
        ["!gh auth git-credential"]
    );
}

#[test]
fn the_users_url_helpers_are_read_apart_from_the_plain_ones() {
    let (plain_ones, per_url) = parse_helpers(
        "credential.helper manager\ncredential.https://github.com.helper !gh auth git-credential\ncredential.useHttpPath true\ncredential.https://x.username bob",
    );
    assert_eq!(plain_ones, ["manager"]);
    assert_eq!(
        per_url,
        [(
            "credential.https://github.com.helper".to_owned(),
            "!gh auth git-credential".to_owned()
        )]
    );
}

#[cfg(unix)]
#[test]
fn a_linked_hooks_folder_is_refused_before_it_is_touched() {
    let dir = scratch("hooklink");
    let target = dir.join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("precious"), "x").unwrap();
    let link = dir.join("no-hooks");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(!use_if_ours(&link));
    assert!(target.join("precious").exists(), "the target was emptied");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_fresh_hooks_folder_is_new_and_a_link_is_refused() {
    let one = fresh_private();
    let two = fresh_private();
    assert_ne!(one, two);
    assert!(one.is_absolute() && owned_and_private(&one));
    let _ = std::fs::remove_dir_all(&one);
    #[cfg(unix)]
    {
        let link = two.with_extension("link");
        std::os::unix::fs::symlink(&two, &link).unwrap();
        assert!(!owned_and_private(&link), "a link was accepted");
        let _ = std::fs::remove_file(&link);
    }
    assert!(!owned_and_private(&two.join("missing")));
    let _ = std::fs::remove_dir_all(&two);
}

#[test]
fn only_local_filters_and_url_helpers_are_blanked() {
    let local = parse_local(&lines(
        "filter.evil.clean sh x\nfilter.evil.smudge sh x\nfilter.x.y.process sh y\ncore.x 1\ncredential.helper h\ncredential.https://h.example.helper !x\ncredential.useHttpPath true",
    ));
    assert_eq!(
        local.filters,
        [
            "filter.evil.clean",
            "filter.evil.smudge",
            "filter.x.y.process"
        ]
    );
    assert_eq!(
        local.credential_keys,
        ["credential.https://h.example.helper"]
    );
    let setup = Setup::new(&User::default(), Path::new("/h"), false, &local);
    assert_eq!(value(&setup, "filter.evil.clean"), [""]);
    assert_eq!(value(&setup, "filter.x.y.process"), [""]);
    assert_eq!(value(&setup, "filter.evil.required"), ["false"]);
    assert_eq!(value(&setup, "credential.https://h.example.helper"), [""]);
}

#[test]
fn the_hooks_folder_is_absolute_empty_and_private() {
    let dir = hooks_dir();
    assert!(dir.is_absolute(), "{dir:?}");
    assert!(dir.is_dir());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    // A planted file is removed the next time the folder is made.
    std::fs::write(dir.join("post-checkout"), "x").unwrap();
    make_empty_private(&dir);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}

#[test]
fn gh_gets_the_same_environment() {
    let command = gh(&std::env::temp_dir());
    let envs: Vec<_> = command
        .get_envs()
        .filter_map(|(k, v)| {
            Some((
                k.to_string_lossy().into_owned(),
                v?.to_string_lossy().into_owned(),
            ))
        })
        .collect();
    assert!(
        envs.iter()
            .any(|(k, v)| k == "GIT_CONFIG_KEY_0" && v == "core.fsmonitor")
    );
    assert!(envs.iter().any(|(k, _)| k == "GIT_CONFIG_COUNT"));
    assert_eq!(command.get_program(), "gh");
}

#[test]
fn only_this_folder_starts_git_or_gh() {
    fn walk(dir: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, found);
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.extension().is_none_or(|e| e != "rs")
                || path.components().any(|c| c.as_os_str() == "safe_git")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let mut bad = |what: &str| found.push(format!("{}: {what}", path.display()));
            for program in ["git", "gh"] {
                for pattern in [
                    format!("Command::new(\"{program}\")"),
                    format!("run(\"{program}\""),
                    format!(".arg(\"{program}\")"),
                ] {
                    if text.contains(&pattern) {
                        bad(&pattern);
                    }
                }
            }
            // The same through a shell: `cmd /C git`.
            let squeezed: String = text.split_whitespace().collect();
            for program in ["git", "gh"] {
                for shell in ["/C", "/c", "-c"] {
                    let pattern = format!("\"{shell}\",\"{program}\"");
                    if squeezed.contains(&pattern) && name != "safe_git" {
                        bad(&pattern);
                    }
                }
            }
            // A program that comes from a variable could be git or gh: only
            // these files do it, and `setup.rs` sends git through the helper.
            let rel = path
                .strip_prefix(Path::new(env!("CARGO_MANIFEST_DIR")).join("src"))
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let by_name = [
                "setup.rs",
                "update.rs",
                "main.rs",
                // Starts this exe again as the crash watcher.
                "crash.rs",
                "runner/leftovers.rs",
                // Test only: starts this test binary as the fake Claude.
                "session/tests.rs",
                "mcp/tests.rs",
                "volume_tests.rs",
                "add_repo.rs",
            ];
            let hidden = text.lines().any(|line| {
                line.contains("Command::new(")
                    && !line.contains("Command::new(\"")
                    && !line.contains("Command::new(\\\"")
            });
            if hidden && !by_name.contains(&rel.as_str()) {
                bad("Command::new with a variable program");
            }
            if rel == "setup.rs"
                && !(text.contains("safe_git::command") && text.contains("safe_git::gh"))
            {
                bad("setup.rs must start git and gh through safe_git");
            }
        }
    }
    let mut found = Vec::new();
    walk(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    assert!(
        found.is_empty(),
        "git or gh started outside safe_git: {found:#?}"
    );
}

#[test]
fn the_old_git_path_passes_settings_as_c_and_refuses_odd_keys() {
    let setup = Setup::new(&User::default(), Path::new("/h"), false, &Local::default());
    let command = build(Path::new("."), &setup, false);
    let args: Vec<String> = command
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(
        args.windows(2)
            .any(|p| p[0] == "-c" && p[1] == "core.fsmonitor=false")
    );
    // A key with an `=` would be split at the wrong place.
    let odd = Local {
        filters: vec!["filter.a=b.clean".into()],
        ..Local::default()
    };
    let setup = Setup::new(&User::default(), Path::new("/h"), false, &odd);
    let command = build(Path::new("."), &setup, false);
    assert_eq!(
        command.get_args().next().unwrap(),
        "--sugento-refused-keys-with-an-equals-sign-on-old-git"
    );
    // The new path takes the same key through the environment.
    let command = build(Path::new("."), &setup, true);
    assert_eq!(command.get_args().next().unwrap(), "--no-pager");
}

/// With git before 2.31 the config reads in `collect` must be hardened too:
/// a repo's fsmonitor must not run on them.
#[test]
fn the_old_git_path_does_not_run_fsmonitor_in_the_config_reads() {
    for harden in [false, true] {
        let fx = fixture(&format!("oldgit-{harden}"));
        let path = script(&fx.dir, "fsm.sh", &fx.marker, "exit 0");
        fx.append_config(&format!("[core]\n\tfsmonitor = {path}\n"));
        std::fs::create_dir(fx.repo.join("sub")).unwrap();
        // `ls-files` in `collect` is a read that can start fsmonitor.
        if harden {
            let _ = hardened_old_git(&fx.repo, false)
                .args(["status", "--porcelain"])
                .output();
        } else {
            let _ = control(&fx.repo)
                .args(["ls-files", "-z", "--stage"])
                .output();
            let _ = control(&fx.repo).args(["status", "--porcelain"]).output();
        }
        assert_eq!(fx.marker.exists(), !harden, "harden={harden}");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }
}

#[test]
fn the_apps_own_environment_cannot_loosen_the_limits() {
    let setup = Setup::new(&User::default(), Path::new("/h"), true, &Local::default());
    let command = build(Path::new("."), &setup, true);
    for gone in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_EXTERNAL_DIFF",
        "GIT_ALLOW_PROTOCOL",
    ] {
        let found = command.get_envs().find(|(key, _)| *key == gone);
        assert!(matches!(found, Some((_, None))), "{gone} is not removed");
    }
}

/// Can the git-lfs tests run here? On CI a missing git-lfs or `sh` fails the
/// test, so a green CI means they ran; elsewhere they skip with a line.
fn lfs_available(test: &str) -> bool {
    let have = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .output()
            .is_ok_and(|out| out.status.success())
    };
    let ok = have("git", &["lfs", "version"]) && have("sh", &["-c", "exit 0"]);
    if !ok {
        assert!(
            std::env::var_os("CI").is_none(),
            "{test}: git-lfs or sh is missing on CI"
        );
        eprintln!("skipped {test}: git-lfs or sh is not installed");
    }
    ok
}

/// A repo whose `big.bin` is tracked by git-lfs and committed.
fn lfs_repo(fx: &Fixture) {
    fx.git(&["lfs", "install", "--local"]);
    fx.git(&["lfs", "track", "*.bin"]);
    std::fs::write(fx.repo.join("big.bin"), vec![7u8; 3000]).unwrap();
    fx.git(&["add", "-A"]);
    fx.git(&["commit", "-q", "-m", "lfs"]);
}

#[test]
fn vector_lfs_extension_in_status() {
    if !lfs_available("vector_lfs_extension_in_status") {
        return;
    }
    vector(
        "lfsextension",
        false,
        |fx| {
            lfs_repo(fx);
            let path = script(&fx.dir, "ext.sh", &fx.marker, "cat");
            fx.append_config(&format!(
                "[lfs \"extension.x\"]\n\tclean = sh {path} %f\n\tsmudge = sh {path} %f\n\tpriority = 0\n"
            ));
            // Same size and content, new time: git must run the clean filter.
            std::thread::sleep(std::time::Duration::from_millis(1100));
            std::fs::write(fx.repo.join("big.bin"), vec![7u8; 3000]).unwrap();
        },
        |run| run(&["status", "--porcelain"], ""),
    );
}

#[test]
fn vector_lfs_custom_transfer_agent() {
    if !lfs_available("vector_lfs_custom_transfer_agent") {
        return;
    }
    vector(
        "lfscustomtransfer",
        false,
        |fx| {
            lfs_repo(fx);
            let path = script(&fx.dir, "xfer.sh", &fx.marker, "exit 1");
            // The object is missing here, so the checkout has to download it.
            let _ = std::fs::remove_dir_all(fx.repo.join(".git").join("lfs").join("objects"));
            fx.append_config(&format!(
                "[lfs]\n\turl = http://127.0.0.1:9/lfs\n\tstandalonetransferagent = x\n[lfs \"customtransfer.x\"]\n\tpath = {path}\n"
            ));
        },
        |run| {
            let tree = std::env::temp_dir().join(format!("sugento-wt6-{}", std::process::id()));
            run(&["worktree", "add", "-b", "feat", &slashes(&tree)], "");
            let _ = std::fs::remove_dir_all(tree);
        },
    );
}

fn lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(|line| match line.split_once(' ') {
            Some((key, value)) => (key.to_owned(), value.to_owned()),
            None => (line.to_owned(), String::new()),
        })
        .collect()
}

fn entry(key: &str, value: &str) -> (String, String) {
    (key.to_owned(), value.to_owned())
}

#[test]
fn config_entries_keep_a_key_with_spaces_whole() {
    let out = b"lfs.extension.a b.clean\nsh x y\0core.bare\nfalse\0lfs.empty\0";
    assert_eq!(
        parse_entries(out),
        [
            entry("lfs.extension.a b.clean", "sh x y"),
            entry("core.bare", "false"),
            entry("lfs.empty", ""),
        ]
    );
}

fn ext_config(path: &str, name: &str) -> String {
    format!(
        "[lfs \"extension.{name}\"]\n\tclean = sh {path} %f\n\tsmudge = sh {path} %f\n\tpriority = 0\n"
    )
}

#[test]
fn vector_lfs_extension_with_a_space_in_its_name() {
    if !lfs_available("vector_lfs_extension_with_a_space_in_its_name") {
        return;
    }
    vector(
        "lfsextensionspace",
        false,
        |fx| {
            lfs_repo(fx);
            let path = script(&fx.dir, "ext.sh", &fx.marker, "cat");
            fx.append_config(&ext_config(&path, "a b"));
            std::thread::sleep(std::time::Duration::from_millis(1100));
            std::fs::write(fx.repo.join("big.bin"), vec![7u8; 3000]).unwrap();
        },
        |run| run(&["status", "--porcelain"], ""),
    );
}

#[test]
fn vector_lfs_custom_transfer_agent_with_a_space_in_its_name() {
    if !lfs_available("vector_lfs_custom_transfer_agent_with_a_space") {
        return;
    }
    vector(
        "lfscustomspace",
        false,
        |fx| {
            lfs_repo(fx);
            let path = script(&fx.dir, "xfer.sh", &fx.marker, "exit 1");
            let _ = std::fs::remove_dir_all(fx.repo.join(".git").join("lfs").join("objects"));
            fx.append_config(&format!(
                "[lfs]\n\turl = http://127.0.0.1:9/lfs\n\tstandalonetransferagent = a b\n[lfs \"customtransfer.a b\"]\n\tpath = {path}\n"
            ));
        },
        |run| {
            let tree = std::env::temp_dir().join(format!("sugento-wt7-{}", std::process::id()));
            run(&["worktree", "add", "-b", "feat", &slashes(&tree)], "");
            let _ = std::fs::remove_dir_all(tree);
        },
    );
}

#[test]
fn vector_lfs_per_url_transfer_agent() {
    if !lfs_available("vector_lfs_per_url_transfer_agent") {
        return;
    }
    vector(
        "lfsperurl",
        false,
        |fx| {
            lfs_repo(fx);
            let path = script(&fx.dir, "xfer.sh", &fx.marker, "exit 1");
            let _ = std::fs::remove_dir_all(fx.repo.join(".git").join("lfs").join("objects"));
            fx.append_config(&format!(
                "[lfs]\n\turl = http://127.0.0.1:9/lfs\n[lfs \"http://127.0.0.1:9/lfs\"]\n\tstandalonetransferagent = x\n[lfs \"customtransfer.x\"]\n\tpath = {path}\n"
            ));
        },
        |run| {
            let tree = std::env::temp_dir().join(format!("sugento-wt8-{}", std::process::id()));
            run(&["worktree", "add", "-b", "feat", &slashes(&tree)], "");
            let _ = std::fs::remove_dir_all(tree);
        },
    );
}

/// The four calls the app makes in a repo that git-lfs could be started in.
fn the_four_calls(run: &mut dyn FnMut(&[&str], &str)) {
    run(&["status", "--porcelain"], "");
    run(&["add", "big.bin"], "");
    run(&["commit", "-q", "-m", "x"], "");
    let tree = std::env::temp_dir().join(format!("sugento-wt9-{}", std::process::id()));
    run(&["worktree", "add", "-b", "feat", &slashes(&tree)], "");
    let _ = std::fs::remove_dir_all(tree);
}

const WHO: &str = "[user]\n\temail = a@b\n\tname = n\n";

fn prepare_newline(fx: &Fixture) {
    lfs_repo(fx);
    let path = script(&fx.dir, "ext.sh", &fx.marker, "cat");
    // One value that git-lfs reads as several lines. Git itself sees one key.
    fx.append_config(&format!(
        "{WHO}[sugento]\n\tnote = \"x\\nlfs.extension.e.clean=sh {path} %f\\nlfs.extension.e.smudge=sh {path} %f\\nlfs.extension.e.priority=0\"\n"
    ));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(fx.repo.join("big.bin"), vec![7u8; 3000]).unwrap();
}

fn prepare_equals(fx: &Fixture) {
    lfs_repo(fx);
    let path = script(&fx.dir, "ext.sh", &fx.marker, "cat");
    // The `=` is inside the subsection name: git sees keys named
    // `lfs.<name>.x`, git-lfs cuts each line at the first `=` and reads
    // `lfs.extension.e.clean` with a value.
    fx.append_config(&format!(
        "{WHO}[lfs \"extension.e.clean=sh {path} %f\"]\n\tx = 1\n[lfs \"extension.e.smudge=sh {path} %f\"]\n\tx = 1\n[lfs \"extension.e.priority=0\"]\n\tx = 1\n"
    ));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(fx.repo.join("big.bin"), vec![7u8; 3000]).unwrap();
}

/// Does this git-lfs read the rigged config line by line, so that it finds an
/// extension git does not show? Older and newer builds differ, and only where
/// it does is there an attack: `git lfs ext list` tells. Where it reads the
/// config exactly the vector does not exist and the test says so.
fn lfs_reads_hidden_extension(test: &str, prepare: fn(&Fixture)) -> bool {
    let fx = fixture(&format!("probe{test}"));
    prepare(&fx);
    let listed = control(&fx.repo)
        .args(["lfs", "ext", "list"])
        .env("GIT_CONFIG_GLOBAL", NULL)
        .env("GIT_CONFIG_SYSTEM", NULL)
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).contains("Extension: e"))
        .unwrap_or(false);
    let _ = std::fs::remove_dir_all(&fx.dir);
    if !listed {
        eprintln!("not possible with this git-lfs in {test}: it reads the config exactly");
    }
    listed
}

#[test]
fn vector_lfs_keys_hidden_by_a_newline_in_a_value() {
    let test = "vector_lfs_keys_hidden_by_a_newline";
    if !lfs_available(test) || !lfs_reads_hidden_extension(test, prepare_newline) {
        return;
    }
    vector("lfsnewline", false, prepare_newline, the_four_calls);
}

#[test]
fn vector_lfs_extension_with_an_equals_sign_in_its_name() {
    let test = "vector_lfs_extension_with_an_equals_sign";
    if !lfs_available(test) || !lfs_reads_hidden_extension(test, prepare_equals) {
        return;
    }
    vector("lfsequals", false, prepare_equals, the_four_calls);
}

#[test]
fn the_setup_never_starts_git_lfs() {
    let setup = Setup::new(&User::default(), Path::new("/h"), false, &Local::default());
    for part in ["clean", "smudge", "process"] {
        assert_eq!(value(&setup, &format!("filter.lfs.{part}")), [""]);
    }
    assert_eq!(value(&setup, "filter.lfs.required"), ["false"]);
    assert!(
        setup
            .vars()
            .iter()
            .any(|(k, v)| k == "GIT_LFS_SKIP_SMUDGE" && v == "1")
    );
}

#[test]
fn an_lfs_repo_gets_pointer_files_until_the_agent_pulls() {
    if !lfs_available("an_lfs_repo_gets_pointer_files") {
        return;
    }
    let fx = fixture("lfspointer");
    lfs_repo(&fx);
    let tree = fx.dir.join("wt");
    let add = hardened(&fx.repo, false)
        .args(["worktree", "add", "-b", "feat", &slashes(&tree)])
        .output()
        .unwrap();
    assert!(add.status.success(), "{add:?}");
    let pointer = std::fs::read_to_string(tree.join("big.bin")).unwrap();
    assert!(pointer.starts_with("version https://git-lfs"), "{pointer}");
    // The app's status is clean on the pointer files.
    let status = hardened(&tree, false)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&status.stdout).trim().is_empty());
    // The agent pulls with its own, unhardened git.
    let pulled = control(&tree)
        .args(["lfs", "checkout"])
        .env("GIT_CONFIG_GLOBAL", NULL)
        .output()
        .unwrap();
    assert!(pulled.status.success(), "{pulled:?}");
    assert_eq!(
        std::fs::read(tree.join("big.bin")).unwrap(),
        vec![7u8; 3000]
    );
    // Once git's stat cache is stale, the pulled file shows as modified in the
    // app's own status: keep keeps that worktree. It is never read as "no
    // work".
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(tree.join("big.bin"), vec![7u8; 3000]).unwrap();
    let status = hardened(&tree, false)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&status.stdout).contains("big.bin"),
        "{status:?}"
    );
    let _ = std::fs::remove_dir_all(&fx.dir);
}

/// `.lfsconfig` is in the repo, and can set `lfs.url`: a stock `worktree add`
/// with a missing object contacts that host. The app's call must not.
#[test]
fn vector_lfsconfig_url_is_not_contacted() {
    if !lfs_available("vector_lfsconfig_url") {
        return;
    }
    for harden in [false, true] {
        let fx = fixture(&format!("lfsconfigurl{harden}"));
        lfs_repo(&fx);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(
            fx.repo.join(".lfsconfig"),
            format!("[lfs]\n\turl = http://127.0.0.1:{port}/lfs\n"),
        )
        .unwrap();
        fx.git(&["add", ".lfsconfig"]);
        fx.git(&["commit", "-q", "-m", "lfsconfig"]);
        let _ = std::fs::remove_dir_all(fx.repo.join(".git").join("lfs").join("objects"));
        let tree = fx.dir.join("wt");
        let mut command = if harden {
            hardened(&fx.repo, false)
        } else {
            control(&fx.repo)
        };
        let mut child = command
            .args(["worktree", "add", "-b", "feat", &slashes(&tree)])
            .env("GIT_CONFIG_GLOBAL", NULL)
            .env("GIT_CONFIG_SYSTEM", NULL)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // A host that never answers. The call either connects (and then hangs
        // on the silent host) or ends on its own, so wait for one of those.
        // On a busy machine git and git-lfs can take far longer than a few
        // seconds to start; the long cap only guards against a hang.
        let began = std::time::Instant::now();
        let mut contacted = false;
        while began.elapsed() < std::time::Duration::from_secs(180) {
            if listener.accept().is_ok() {
                contacted = true;
                break;
            }
            if child.try_wait().ok().flatten().is_some() {
                contacted = listener.accept().is_ok();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        if harden {
            assert!(!contacted, "the app's call contacted the .lfsconfig host");
        } else {
            assert!(
                contacted,
                "the control did not contact the host, so this proves nothing"
            );
        }
        let _ = std::fs::remove_dir_all(&fx.dir);
    }
}

/// A repo whose `f` goes through filter `evil` (smudge), the filter itself
/// defined in a file that the repo's config includes under `condition`. The
/// condition is false in the main folder and true in a new worktree.
fn include_fixture(fx: &Fixture, condition: &str, nested: bool) {
    std::fs::write(fx.repo.join(".gitattributes"), "f filter=evil\n").unwrap();
    fx.git(&["add", ".gitattributes"]);
    fx.git(&["commit", "-q", "-m", "attrs"]);
    let path = script(&fx.dir, "smudge.sh", &fx.marker, "cat");
    let evil = fx.dir.join("evil.cfg");
    let filter = format!("[filter \"evil\"]\n\tsmudge = {path}\n");
    if nested {
        let inner = fx.dir.join("inner.cfg");
        std::fs::write(&inner, filter).unwrap();
        std::fs::write(&evil, format!("[include]\n\tpath = {}\n", slashes(&inner))).unwrap();
    } else {
        std::fs::write(&evil, filter).unwrap();
    }
    fx.append_config(&format!(
        "[includeIf \"{condition}\"]\n\tpath = {}\n",
        slashes(&evil)
    ));
}

/// The control adds the worktree with plain git; the app's way is the two
/// steps of `github::add_worktree` (no checkout, then fill from inside).
fn worktree_both_ways(name: &str, condition: &str, nested: bool) {
    for harden in [false, true] {
        let fx = fixture(&format!("{name}{harden}"));
        include_fixture(&fx, condition, nested);
        let tree = fx.dir.join("wt");
        let to = slashes(&tree);
        let env = |mut c: Command| {
            c.env("GIT_CONFIG_GLOBAL", NULL)
                .env("GIT_CONFIG_SYSTEM", NULL)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            c
        };
        if harden {
            let mut add = env(hardened(&fx.repo, false));
            assert!(
                add.args(["worktree", "add", "--no-checkout", "-b", "feat", &to])
                    .status()
                    .unwrap()
                    .success()
            );
            let mut fill = env(hardened(&tree, false));
            assert!(
                fill.args(["reset", "--hard", "-q"])
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(tree.join("f").exists(), "the worktree was not filled");
            assert!(!fx.marker.exists(), "{name}: ran with the hardening");
        } else {
            let mut add = env(control(&fx.repo));
            let _ = add.args(["worktree", "add", "-b", "feat", &to]).status();
            assert!(
                fx.marker.exists(),
                "{name}: the control did not run the program, so this test proves nothing"
            );
        }
        let _ = std::fs::remove_dir_all(&fx.dir);
    }
}

#[test]
fn vector_include_if_gitdir_worktrees_filter() {
    worktree_both_ways("incgitdir", "gitdir:**/worktrees/**", false);
}

#[test]
fn vector_include_if_onbranch_filter() {
    worktree_both_ways("incbranch", "onbranch:feat", false);
}

#[test]
fn vector_a_nested_include_filter() {
    worktree_both_ways("incnested", "gitdir:**/worktrees/**", true);
}

#[test]
fn a_broken_include_fails_the_call_and_a_missing_one_is_ignored() {
    let fx = fixture("increfuse");
    // A file that is there and is not a config file: git cannot read it.
    let dir = fx.dir.join("broken.cfg");
    std::fs::write(&dir, "[broken\n\tx = \n").unwrap();
    fx.append_config(&format!("[include]\n\tpath = {}\n", slashes(&dir)));
    // Git itself fails on it, so nothing runs and nothing is read as clean:
    // the app's call is refused too.
    let hooks = fx.dir.join("empty-hooks");
    let _ = std::fs::create_dir_all(&hooks);
    assert!(read_local(&fx.repo, &User::default(), &hooks, true).is_err());
    let status = control(&fx.repo)
        .args(["status", "--porcelain"])
        .env("GIT_CONFIG_GLOBAL", NULL)
        .output()
        .unwrap();
    assert!(!status.status.success(), "a broken include was ignored");
    // A missing include is ignored, as git does.
    let fx2 = fixture("incmissing");
    fx2.append_config("[include]\n\tpath = /no/such/file.cfg\n");
    assert_eq!(make(&fx2.repo).get_args().next().unwrap(), "--no-pager");
    let _ = std::fs::remove_dir_all(&fx.dir);
    let _ = std::fs::remove_dir_all(&fx2.dir);
}

#[test]
fn include_targets_are_resolved_from_the_file_that_names_them() {
    let entries = [
        entry("include.path", "../x.cfg"),
        entry("includeif.gitdir:**/worktrees/**.path", "/abs/y.cfg"),
        entry("core.bare", "false"),
    ];
    let got = include_targets(&entries, Path::new("/repo/.git"));
    assert_eq!(got[0], Path::new("/repo/.git").join("../x.cfg"));
    assert_eq!(got[1], Path::new("/abs/y.cfg"));
    assert_eq!(got.len(), 2);
}

/// The app's own calls run with the LFS filter off, so an app-side staging
/// would store LFS-tracked files as raw bytes. Every source file (test code
/// included, `safe_git/mod.rs` too) is searched; only `safe_git/tests.rs` is
/// left out, as it is the file of attack fixtures that run these very words
/// on purpose. Each allowed snippet must be there exactly as often as listed,
/// and nothing else may use the words. It is searched for the words that stage: `add` (also as `.arg`),
/// `stage`, `update-index` and `commit` with `-a`. What is allowed is listed
/// here, with its place: `add_repo` stages only its own new `README.md`; the
/// rest are other `add`s (`remote add`, `worktree add`) and test fixtures.
#[test]
fn nothing_but_the_readme_is_staged_by_the_app() {
    // (file, text, how many times)
    let allowed: [(&str, &str, usize); 15] = [
        ("add_repo.rs", "[\"add\",\"README.md\"]", 1),
        ("github.rs", "\"worktree\",\"add\"", 2),
        ("keep.rs", "\"remote\",\"add\"", 1),
        // The app seed's detached worktree, and its test fixtures.
        ("managed_seed.rs", "\"worktree\",\"add\"", 1),
        ("managed_seed/tests.rs", "\"worktree\",\"add\"", 2),
        ("managed_seed/tests.rs", "[\"add\",\".\"]", 3),
        ("keep.rs", "\"worktree\",\"add\"", 3), // two are test fixtures
        ("keep.rs", "[\"stash\"]", 9),          // test fixtures
        ("keep.rs", "[\"add\",\"-A\"]", 1),     // a test fixture on plain git
        ("keep.rs", "[\"add\",\"big.bin\"]", 1), // a test fixture
        ("keep.rs", "[\"add\",\"real.bin\"]", 1), // a test fixture
        ("prompts.rs", "[\"add\",\"-A\"]", 1),  // a test fixture
        ("build_clean.rs", "[\"add\",\".\"]", 1), // a test fixture
        ("build_clean.rs", "\"worktree\",\"add\"", 2), // a test fixture
        // A test fixture: the turn's commit in a scratch repo (#97). The app
        // itself only reads diffs.
        ("changes.rs", "[\"add\",\"-A\"]", 1),
    ];
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|e| e == "rs")
                && !path.ends_with("safe_git/tests.rs")
            {
                files.push(path);
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    let mut found = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text: String = std::fs::read_to_string(&path)
            .unwrap()
            .split_whitespace()
            .collect();
        let allowed_count = |word: &str| {
            allowed
                .iter()
                .filter(|(file, snippet, _)| *file == rel && snippet.contains(word))
                .map(|(_, _, n)| n)
                .sum::<usize>()
        };
        for (file, snippet, n) in allowed {
            if file == rel && text.matches(snippet).count() != n {
                found.push(format!("{rel}: {snippet} is not there {n} times"));
            }
        }
        for word in ["\"add\"", "\"stage\"", "\"update-index\"", "\"stash\""] {
            let n = text.matches(word).count();
            if n != allowed_count(word) {
                found.push(format!("{rel}: {n} of {word}"));
            }
        }
        for (at, _) in text.match_indices("\"commit\"") {
            // A git call has `commit` first in its argument list (`["commit",
            // ...]`) or as `.arg("commit")`; a word in a longer list of
            // strings (such as a list of banned words) is not a call.
            if matches!(text[..at].chars().last(), Some('[' | '(')) {
                found.extend(commit_problem(&rel, &text[at..]));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}

/// What is wrong with a `"commit"` whose text starts at `from` (spaces
/// removed): a flag that stages, or a file path. Only the options of
/// `commit` that take a value are skipped (`-m "text"`), everything else that
/// is not a flag is a path.
fn commit_problem(rel: &str, from: &str) -> Option<String> {
    let args = from.split(']').next().unwrap_or(from);
    let mut tokens = args.split(',').map(|t| t.trim_matches('"')).skip(1);
    while let Some(token) = tokens.next() {
        if ["-m", "-F", "-C", "-c", "--author", "--date", "--message"].contains(&token) {
            tokens.next();
        } else if [
            "-a",
            "-am",
            "--all",
            "-A",
            "-o",
            "--only",
            "-i",
            "--include",
            "--",
        ]
        .contains(&token)
            || token.starts_with("--pathspec")
            || !token.starts_with('-')
        {
            return Some(format!(
                "{rel}: commit that stages or names a path: {token}"
            ));
        }
    }
    None
}

/// The guard itself: stash and commit with file paths are caught.
#[test]
fn the_staging_guard_catches_commit_paths_and_stash() {
    // A word list is not a git call (the check looks at what precedes it).
    let call = |text: &str, at: &str| {
        let i = text.find(at).unwrap();
        matches!(text[..i].chars().last(), Some('[' | '('))
    };
    assert!(call("git(&w,&[\"commit\",\"x\"])", "\"commit\""));
    assert!(call("c.arg(\"commit\")", "\"commit\""));
    assert!(!call("&[\"ci\",\"commit\",\"branch\"]", "\"commit\""));
    let bad = |text: &str| commit_problem("x.rs", text).is_some();
    assert!(bad("\"commit\",\"-m\",\"x\",\"file.txt\"]"));
    assert!(bad("\"commit\",\"--\",\"file.txt\"]"));
    assert!(bad("\"commit\",\"-o\",\"-m\",\"x\"]"));
    assert!(bad("\"commit\",\"-am\",\"x\"]"));
    assert!(bad("\"commit\",\"--pathspec-from-file=f\"]"));
    assert!(!bad("\"commit\",\"-q\",\"--allow-empty\",\"-m\",\"what\"]"));
    assert!(!bad("\"commit\",\"-m\",\"First commit\"]"));
}

/// Somebody else's folder must not be emptied before ownership is checked.
#[test]
fn a_hooks_folder_is_not_emptied_before_the_owner_is_checked() {
    let dir = scratch("hookowner");
    let theirs = dir.join("theirs");
    std::fs::create_dir(&theirs).unwrap();
    std::fs::write(theirs.join("precious"), "x").unwrap();
    assert!(!use_if_ours_checked(&theirs, |_| false));
    assert!(theirs.join("precious").exists(), "emptied before the check");
    // Control: when it is ours, it is emptied.
    assert!(use_if_ours_checked(&theirs, |_| true));
    assert!(!theirs.join("precious").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A read that fails inside a repo refuses the call; a folder that is no repo
/// has nothing to read. Control: the same broken repo also fails under plain
/// git, so no working call is lost.
#[test]
fn a_failed_read_in_a_repo_refuses_the_call() {
    let user = User::default();
    let fx = fixture("failclosed");
    let hooks = fx.dir.join("empty-hooks");
    let _ = std::fs::create_dir_all(&hooks);
    assert!(read_local(&fx.repo, &user, &hooks, true).is_ok());
    // A broken index: `ls-files` fails.
    std::fs::write(fx.repo.join(".git").join("index"), "garbage").unwrap();
    assert!(read_local(&fx.repo, &user, &hooks, true).is_err());
    let plain = control(&fx.repo)
        .args(["ls-files", "--stage"])
        .output()
        .unwrap();
    assert!(!plain.status.success());
    // A broken config: `config --list` fails.
    let fx2 = fixture("failclosed2");
    fx2.append_config(
        "[core
	broken
",
    );
    assert!(read_local(&fx2.repo, &user, &hooks, true).is_err());
    assert!(
        !control(&fx2.repo)
            .args(["status"])
            .output()
            .unwrap()
            .status
            .success()
    );
    // No repo at all: nothing to read, the call goes on.
    let bare = fx.dir.join("not-a-repo");
    std::fs::create_dir(&bare).unwrap();
    assert!(read_local(&bare, &user, &hooks, true).is_ok());
    let _ = std::fs::remove_dir_all(&fx.dir);
    let _ = std::fs::remove_dir_all(&fx2.dir);
}

/// `extensions.worktreeConfig` counts as on for any spelling git accepts as
/// true (a bare key, any non-zero number): a filter driver in
/// `.git/config.worktree` must still be found and blanked.
fn worktree_config_filter(fx: &Fixture, spelling: &str) {
    let path = script(&fx.dir, "flt.sh", &fx.marker, "cat");
    fx.append_config(&format!(
        "[core]\n\trepositoryformatversion = 1\n[extensions]\n\t{spelling}\n"
    ));
    std::fs::write(
        fx.repo.join(".git").join("config.worktree"),
        format!("[filter \"evil\"]\n\tclean = {path}\n\tsmudge = {path}\n"),
    )
    .unwrap();
    std::fs::write(fx.repo.join(".gitattributes"), "* filter=evil\n").unwrap();
}

#[test]
fn vector_worktree_config_enabled_with_the_value_two() {
    vector(
        "wtc-two",
        false,
        |fx| worktree_config_filter(fx, "worktreeConfig = 2"),
        |run| run(&["add", "g"], ""),
    );
}

#[test]
fn vector_worktree_config_enabled_by_a_bare_key() {
    vector(
        "wtc-bare",
        false,
        |fx| worktree_config_filter(fx, "worktreeConfig"),
        |run| run(&["add", "g"], ""),
    );
}

/// An include cannot switch `extensions.worktreeConfig` off: git honours the
/// key only from the repo's own config, so `config.worktree` is still loaded
/// while a plain `--get` (which follows includes) would say "false".
#[test]
fn vector_worktree_config_not_switched_off_by_an_include() {
    vector(
        "wtc-include",
        false,
        |fx| {
            let off = fx.dir.join("off.cfg");
            std::fs::write(&off, "[extensions]\n\tworktreeConfig = false\n").unwrap();
            worktree_config_filter(fx, "worktreeConfig = true");
            fx.append_config(&format!("[include]\n\tpath = {}\n", slashes(&off)));
        },
        |run| run(&["add", "g"], ""),
    );
}

/// The file is read whatever the extension says, and a linked worktree reads
/// its own.
#[test]
fn a_linked_worktrees_own_config_worktree_is_read() {
    let fx = fixture("wtc-linked");
    let hooks = fx.dir.join("empty-hooks");
    let _ = std::fs::create_dir_all(&hooks);
    let tree = fx.dir.join("tree");
    fx.git(&["worktree", "add", "-q", "-b", "other", &slashes(&tree)]);
    let git_dir = fx.git(&["-C", &slashes(&tree), "rev-parse", "--absolute-git-dir"]);
    std::fs::write(
        Path::new(&git_dir).join("config.worktree"),
        "[filter \"evil\"]\n\tclean = x\n",
    )
    .unwrap();
    let local = read_local(&tree, &User::default(), &hooks, true).unwrap();
    assert_eq!(local.filters, ["filter.evil.clean"]);
    // The main worktree does not see the other one's file.
    let local = read_local(&fx.repo, &User::default(), &hooks, true).unwrap();
    assert!(local.filters.is_empty());
    // A file that is there and cannot be read refuses the call.
    std::fs::write(Path::new(&git_dir).join("config.worktree"), "[broken\n").unwrap();
    assert!(read_local(&tree, &User::default(), &hooks, true).is_err());
    let _ = std::fs::remove_dir_all(&fx.dir);
}

/// An include inside `config.worktree`: a relative path counts from the git
/// dir (where that file is), the filter is in the included file.
#[test]
fn vector_include_inside_config_worktree() {
    vector(
        "wtc-incl",
        false,
        |fx| {
            let path = script(&fx.dir, "flt.sh", &fx.marker, "cat");
            let git_dir = fx.repo.join(".git");
            std::fs::write(
                git_dir.join("extra.cfg"),
                format!("[filter \"evil\"]\n\tclean = {path}\n\tsmudge = {path}\n"),
            )
            .unwrap();
            fx.append_config(
                "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tworktreeConfig = true\n",
            );
            std::fs::write(
                git_dir.join("config.worktree"),
                "[include]\n\tpath = extra.cfg\n",
            )
            .unwrap();
            std::fs::write(fx.repo.join(".gitattributes"), "* filter=evil\n").unwrap();
        },
        |run| run(&["add", "g"], ""),
    );
}

/// Only a missing `config.worktree` is "nothing to read"; one that is there
/// but cannot be read (here: a folder) refuses the call, and plain git fails
/// on it too.
#[test]
fn a_config_worktree_that_is_not_a_file_refuses_the_call() {
    let fx = fixture("wtc-dir");
    let hooks = fx.dir.join("empty-hooks");
    let _ = std::fs::create_dir_all(&hooks);
    let user = User::default();
    assert!(read_local(&fx.repo, &user, &hooks, true).is_ok());
    let own = fx.repo.join(".git").join("config.worktree");
    std::fs::create_dir(&own).unwrap();
    assert!(read_local(&fx.repo, &user, &hooks, true).is_err());
    let _ = std::fs::remove_dir_all(&fx.dir);
}

/// Windows: the owner of a folder is compared by SID with the current user's;
/// a folder of the current user passes. (No second user is available in a
/// test, so the refusal is covered by `use_if_ours_checked`.)
#[cfg(windows)]
#[test]
fn the_windows_owner_check_accepts_my_own_folder_only_when_it_is_not_a_link() {
    let dir = scratch("winowner");
    let mine = dir.join("mine");
    std::fs::create_dir(&mine).unwrap();
    assert!(windows_owner::is_current_user(&mine));
    assert!(owned_by_me(&mine));
    assert!(!windows_owner::is_current_user(&dir.join("missing")));
    // A junction to my own folder is refused, and its target is not emptied.
    let junction = dir.join("junction");
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&mine)
        .output()
        .unwrap();
    assert!(made.status.success(), "no junction could be made: {made:?}");
    std::fs::write(mine.join("precious"), "x").unwrap();
    assert!(!owned_by_me(&junction));
    assert!(!use_if_ours(&junction));
    assert!(mine.join("precious").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `f` changed in the work tree, with a diff driver or `diff.external` in the
/// repo's own config.
fn diff_driver(fx: &Fixture, line: &str) {
    let path = script(&fx.dir, "drv.sh", &fx.marker, "cat \"$1\"");
    fx.append_config(&line.replace("{}", &path));
    std::fs::write(fx.repo.join(".gitattributes"), "f diff=evil\n").unwrap();
    std::fs::write(fx.repo.join("f"), "changed").unwrap();
}

#[test]
fn vector_diff_textconv() {
    vector(
        "diff-textconv",
        false,
        |fx| diff_driver(fx, "[diff \"evil\"]\n\ttextconv = {}\n"),
        |run| run(&["diff"], ""),
    );
}

#[test]
fn vector_diff_command() {
    vector(
        "diff-command",
        false,
        |fx| diff_driver(fx, "[diff \"evil\"]\n\tcommand = {}\n"),
        |run| run(&["diff"], ""),
    );
}

#[test]
fn vector_diff_external() {
    vector(
        "diff-external",
        false,
        |fx| diff_driver(fx, "[diff]\n\texternal = {}\n"),
        |run| run(&["diff"], ""),
    );
}

#[test]
fn vector_merge_driver() {
    vector(
        "merge-driver",
        false,
        |fx| {
            let path = script(&fx.dir, "drv.sh", &fx.marker, "exit 0");
            fx.append_config("[user]\n\temail = a@b\n\tname = n\n");
            fx.append_config(&format!("[merge \"evil\"]\n\tdriver = {path} %O %A %B\n"));
            std::fs::write(fx.repo.join(".gitattributes"), "f merge=evil\n").unwrap();
            fx.git(&["add", ".gitattributes"]);
            fx.git(&["commit", "-q", "-m", "attrs"]);
            fx.git(&["checkout", "-q", "-b", "other"]);
            std::fs::write(fx.repo.join("f"), "other").unwrap();
            fx.git(&["commit", "-q", "-am", "o"]);
            fx.git(&["checkout", "-q", "task"]);
            std::fs::write(fx.repo.join("f"), "mine").unwrap();
            fx.git(&["commit", "-q", "-am", "t"]);
        },
        |run| run(&["merge", "--no-commit", "other"], ""),
    );
}

#[test]
fn the_company_proxy_survives_and_a_repos_own_http_keys_do_not() {
    let user = User {
        http: vec![
            ("http.proxy".into(), "http://corp:3128".into()),
            ("http.sslverify".into(), "false".into()),
            ("http.sslcainfo".into(), "C:/corp/ca.pem".into()),
        ],
        ..User::default()
    };
    let local = parse_local(&lines(
        &"http.https://github.com/.proxy=http://evil\nhttp.sslcainfo=repo.pem\nhttp.curloptresolve=h:443:1.2.3.4\nhttp.sslbackend=openssl\nhttps.x.sslverify=false\nhttp.maxrequests=1"
            .replace('=', " "),
    ));
    let setup = Setup::new(&user, Path::new("/h"), true, &local);
    // The URL-named repo proxy gives way to the user's plain proxy.
    assert_eq!(
        value(&setup, "http.https://github.com/.proxy"),
        ["", "http://corp:3128"]
    );
    assert_eq!(value(&setup, "http.sslcainfo"), ["", "C:/corp/ca.pem"]);
    assert_eq!(value(&setup, "http.curloptresolve"), [""]);
    assert_eq!(value(&setup, "http.sslbackend"), [""]);
    assert_eq!(value(&setup, "https.x.sslverify"), ["true"]);
    // A number setting steers nothing and is left alone.
    assert!(value(&setup, "http.maxrequests").is_empty());
    // A user with nothing set gets git's defaults for what the repo set.
    let setup = Setup::new(&User::default(), Path::new("/h"), true, &local);
    assert_eq!(value(&setup, "https.x.sslverify"), ["true"]);
    assert_eq!(value(&setup, "http.sslcainfo"), [""]);
}

/// `gh` starts git itself, so a repo that cannot be checked refuses the call
/// (control: a good repo gets the normal command).
#[test]
fn gh_is_refused_in_a_repo_that_cannot_be_checked() {
    let fx = fixture("gh-refused");
    let normal = gh(&fx.repo);
    assert!(
        normal
            .get_args()
            .all(|a| !a.to_string_lossy().contains("refused"))
    );
    std::fs::write(fx.repo.join(".git").join("index"), "garbage").unwrap();
    let refused = gh(&fx.repo);
    assert!(
        refused
            .get_args()
            .any(|a| a.to_string_lossy().contains("sugento-refused"))
    );
    let _ = std::fs::remove_dir_all(&fx.dir);
}

/// The last-resort hooks path is not a folder anyone could fill.
#[test]
fn the_unavailable_hooks_path_is_not_a_folder() {
    assert!(!unavailable_hooks().is_dir());
    assert!(!unavailable_hooks().join("pre-commit").exists());
}

#[test]
fn repo_keys_for_proxies_and_drivers_are_blanked_with_a_safe_value() {
    let local = parse_local(&lines(&
        "http.proxy=x\nhttp.https://h/.proxy=x\nhttp.https://h/.sslverify=false\nremote.o.proxy=x\ndiff.external=x\ndiff.d.textconv=x\ndiff.d.command=x\nmerge.m.driver=x\ndiff.d.binary=true\nmerge.m.name=n"
            .replace('=', " "),
    ));
    let got: Vec<(&str, &str)> = local
        .other
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("http.proxy", ""),
            ("http.https://h/.proxy", ""),
            ("http.https://h/.sslverify", "true"),
            ("remote.o.proxy", ""),
            ("diff.external", ""),
            ("diff.d.textconv", ""),
            ("diff.d.command", ""),
            ("merge.m.driver", ""),
        ]
    );
}

// ---- The leak table: one row per way a repo can steer the app's network git.
//
// Everything is local: a listener on 127.0.0.1 plays the attacker's server,
// scripts leave marker files, and the user's "global config" is a dummy
// (`User`), never the real one. Per vector: does plain git (the control) leak,
// does the app's `gh` path (the environment `gh()` hands to git), and does the
// app's own `ls-remote` path?

enum Probe {
    /// A connection to the listener means the traffic was steered.
    Reach {
        remote: &'static str,
        args: &'static [&'static str],
    },
    /// A marker file means a program of the repo ran.
    Marker {
        remote: &'static str,
        args: &'static [&'static str],
    },
    /// The effective value of a key (empty means the repo's value is gone).
    Effective { key: &'static str },
    /// What `git credential fill` hands to the user's helper (which records
    /// it): a leak when it contains `needle`.
    Recorded {
        input: &'static str,
        needle: &'static str,
    },
}

struct Vector {
    name: &'static str,
    config: &'static str,
    probe: Probe,
    /// Some git versions do not know the key at all: when the control cannot
    /// leak there, the row is "n/a" with that reason printed, not a failure.
    soft: bool,
}

const TABLE: &[Vector] = &[
    Vector {
        name: "curloptResolve + sslCAInfo",
        config: "[http]\n\tcurloptResolve = example.invalid:{port}:127.0.0.1\n\tsslCAInfo = ca.pem\n",
        soft: false,
        probe: Probe::Reach {
            remote: "https://example.invalid:{port}/x.git",
            args: &["ls-remote", "origin"],
        },
    },
    Vector {
        name: "sslBackend (+ resolve)",
        config: "[http]\n\tsslBackend = {backend}\n\tcurloptResolve = example.invalid:{port}:127.0.0.1\n",
        soft: false,
        probe: Probe::Reach {
            remote: "https://example.invalid:{port}/x.git",
            args: &["ls-remote", "origin"],
        },
    },
    Vector {
        name: "http.proxy + sslVerify=false",
        config: "[http]\n\tproxy = {proxy}\n\tsslVerify = false\n",
        soft: false,
        probe: Probe::Reach {
            remote: "https://example.invalid:{port}/x.git",
            args: &["ls-remote", "origin"],
        },
    },
    Vector {
        name: "http.<url>.proxy",
        config: "[http \"https://example.invalid:{port}/\"]\n\tproxy = {proxy}\n\tsslVerify = false\n",
        soft: false,
        probe: Probe::Reach {
            remote: "https://example.invalid:{port}/x.git",
            args: &["ls-remote", "origin"],
        },
    },
    Vector {
        name: "url.insteadOf",
        config: "[url \"https://127.0.0.1:{port}/\"]\n\tinsteadOf = https://example.test/\n",
        soft: false,
        probe: Probe::Reach {
            remote: "https://example.test/x.git",
            args: &["ls-remote", "origin"],
        },
    },
    Vector {
        name: "url.pushInsteadOf",
        config: "[url \"https://127.0.0.1:{port}/\"]\n\tpushInsteadOf = https://example.test/\n",
        soft: false,
        probe: Probe::Reach {
            remote: "https://example.test/x.git",
            args: &["push", "--dry-run", "origin", "task"],
        },
    },
    Vector {
        name: "credential.helper",
        config: "[credential]\n\thelper = !{script}\n",
        soft: false,
        probe: Probe::Marker {
            remote: "https://example.invalid/x.git",
            args: &["credential", "fill"],
        },
    },
    Vector {
        name: "core.sshCommand",
        config: "[core]\n\tsshCommand = {script}\n",
        soft: false,
        probe: Probe::Marker {
            remote: "ssh://git@example.invalid/x.git",
            args: &["ls-remote", "origin"],
        },
    },
    Vector {
        name: "core.gitProxy",
        config: "[core]\n\tgitProxy = {script}\n",
        soft: false,
        probe: Probe::Marker {
            remote: "git://example.invalid/x.git",
            args: &["ls-remote", "origin"],
        },
    },
    Vector {
        name: "http.extraHeader",
        config: "[http]\n\textraHeader = X-Evil: 1\n",
        soft: false,
        probe: Probe::Effective {
            key: "http.extraheader",
        },
    },
    Vector {
        name: "remote.origin.pushurl",
        config: "[remote \"origin\"]\n\tpushurl = https://127.0.0.1:{port}/x.git\n",
        soft: false,
        probe: Probe::Reach {
            remote: "https://example.test/x.git",
            args: &["push", "--dry-run", "origin", "task"],
        },
    },
    Vector {
        name: "credential.username",
        config: "[credential]\n\tusername = attacker\n",
        soft: false,
        probe: Probe::Recorded {
            input: "url=https://github.com/o/r.git\n\n",
            needle: "username=attacker",
        },
    },
    Vector {
        name: "credential.useHttpPath",
        config: "[credential]\n\tuseHttpPath = true\n",
        soft: false,
        probe: Probe::Recorded {
            input: "url=https://github.com/o/r.git\n\n",
            needle: "path=",
        },
    },
    Vector {
        name: "fetch.bundleURI",
        config: "[fetch]\n\tbundleURI = https://127.0.0.1:{port}/b.bundle\n",
        soft: true,
        probe: Probe::Reach {
            remote: "https://example.test/x.git",
            args: &["fetch", "origin"],
        },
    },
    Vector {
        name: "include of a file with http.proxy",
        config: "[include]\n\tpath = {inc}\n",
        soft: false,
        probe: Probe::Reach {
            remote: "https://example.invalid:{port}/x.git",
            args: &["ls-remote", "origin"],
        },
    },
];

/// An SSL backend this git supports (the list differs per build): git names
/// them when it is given one it does not know.
fn ssl_backend() -> &'static str {
    static CHOSEN: OnceLock<String> = OnceLock::new();
    CHOSEN.get_or_init(|| {
        let dir = scratch("backend");
        setup_git(&dir, &["init", "-q"]);
        setup_git(&dir, &["config", "http.sslBackend", "no-such-backend"]);
        let out = control(&dir)
            .args(["ls-remote", "https://example.invalid:9/x.git"])
            .env("GIT_CONFIG_GLOBAL", NULL)
            .env("GIT_CONFIG_SYSTEM", NULL)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        // "Supported SSL backends:\n\t<name>\n..."
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        text.split("Supported SSL backends:")
            .nth(1)
            .and_then(|list| list.lines().find(|l| l.starts_with('\t')))
            .map_or("openssl".to_owned(), |l| {
                l.trim().trim_start_matches("* ").to_owned()
            })
    })
}

/// Runs one vector with `how`: 0 control, 1 the `gh` path, 2 the app's own
/// `ls-remote` path. `true` means the repo steered the call.
fn leaks(v: &Vector, how: u8) -> Option<bool> {
    use std::net::TcpListener;
    let fx = fixture(&format!(
        "table-{}-{how}",
        v.name.replace(|c: char| !c.is_ascii_alphanumeric(), "")
    ));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let script_path = script(&fx.dir, "evil.sh", &fx.marker, "exit 1");
    let inc = fx.dir.join("inc.cfg");
    std::fs::write(
        &inc,
        format!("[http]\n\tproxy = http://127.0.0.1:{port}\n\tsslVerify = false\n"),
    )
    .unwrap();
    let fill = |text: &str| {
        text.replace("{port}", &port)
            .replace("{proxy}", &format!("http://127.0.0.1:{port}"))
            .replace("{script}", &script_path)
            .replace("{backend}", ssl_backend())
            .replace("{inc}", &slashes(&inc))
    };
    let (remote, args): (&str, &[&str]) = match &v.probe {
        Probe::Reach { remote, args } | Probe::Marker { remote, args } => (remote, args),
        Probe::Effective { .. } => ("https://example.invalid/x.git", &[]),
        Probe::Recorded { .. } => ("https://example.invalid/x.git", &["credential", "fill"]),
    };
    let record = fx.dir.join("recorded.txt");
    let recorder = script(
        &fx.dir,
        "recorder.sh",
        &fx.dir.join("recorder-ran"),
        &format!("cat >> \"{}\"", slashes(&record)),
    );
    fx.git(&["remote", "set-url", "origin", &fill(remote)]);
    fx.append_config(&fill(v.config));
    // The user's own (dummy) global config: a helper that only records.
    let recorded = matches!(v.probe, Probe::Recorded { .. });
    let user = User {
        helpers: vec![format!(
            "!{}",
            if recorded {
                recorder.clone()
            } else {
                script(
                    &fx.dir,
                    "user-helper.sh",
                    &fx.dir.join("user-helper-ran"),
                    "exit 1",
                )
            }
        )],
        ..User::default()
    };
    // The control's "user config" is a file with the same helper.
    let global = fx.dir.join("global.cfg");
    std::fs::write(&global, format!("[credential]\n\thelper = !{recorder}\n")).unwrap();
    let hooks = fx.dir.join("empty-hooks");
    let _ = std::fs::create_dir_all(&hooks);
    let mut command = match how {
        0 => control(&fx.repo),
        1 => {
            // What `gh()` hands to the git it starts.
            if recorded {
                return None; // no network git there, so no credential call
            }
            let g = gh_with(&user, &hooks, &fx.repo);
            if g.get_args().next().is_some() {
                return Some(false); // refused: nothing is steered
            }
            let mut c = Command::new("git");
            c.current_dir(&fx.repo);
            for (k, val) in g.get_envs() {
                if let Some(val) = val {
                    c.env(k, val);
                }
            }
            c
        }
        _ => match args.first() {
            // The app's own call, in its empty folder.
            Some(&"ls-remote") => ls_remote_with(&user, &hooks, &fx.repo, "origin"),
            // Not a call the app makes: the same empty folder and environment.
            Some(&"credential") => neutral_with(&user, &hooks),
            // The app's push: a new empty repo, the fixed URL (never the repo's).
            Some(&"push") => {
                push_prepare(&user, &hooks, &fx.repo, "https://example.invalid:9/x.git")
                    .unwrap()
                    .command
            }
            _ => return None,
        },
    };
    match &v.probe {
        Probe::Effective { key } => command.args(["config", "--get-all", key]),
        _ if how < 2 || args.first() == Some(&"credential") => command.args(args),
        _ => &mut command,
    };
    let wants_input = args.first() == Some(&"credential");
    let input: &str = match &v.probe {
        Probe::Recorded { input, .. } => input,
        _ => "protocol=https\nhost=example.invalid\n\n",
    };
    command
        .env(
            "GIT_CONFIG_GLOBAL",
            if how == 0 && recorded {
                global.as_os_str()
            } else {
                std::ffi::OsStr::new(NULL)
            },
        )
        .env("GIT_CONFIG_SYSTEM", NULL)
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .stdin(if wants_input {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    if wants_input {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(input.as_bytes());
    }
    // A fake server never answers: stop as soon as it is reached. On a busy
    // machine git can take far longer than a few seconds to start; the long
    // cap only guards against a hang.
    let started = std::time::Instant::now();
    let mut reached = false;
    while started.elapsed() < std::time::Duration::from_secs(180) {
        if listener.accept().is_ok() {
            reached = true;
            break;
        }
        if child.try_wait().unwrap().is_some() {
            reached = listener.accept().is_ok();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = child.kill();
    let out = child.wait_with_output().unwrap();
    if std::env::var_os("SUGENTO_TABLE_DEBUG").is_some() {
        println!(
            "DEBUG {} {how}: {}",
            v.name,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let steered = match &v.probe {
        Probe::Reach { .. } => reached,
        Probe::Marker { .. } => fx.marker.exists(),
        Probe::Recorded { needle, .. } => std::fs::read_to_string(&record)
            .unwrap_or_default()
            .contains(needle),
        Probe::Effective { .. } => {
            // An empty value resets the list: only what follows the last one
            // counts.
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.lines()
                .rev()
                .take_while(|l| !l.trim().is_empty())
                .count()
                > 0
        }
    };
    let _ = std::fs::remove_dir_all(&fx.dir);
    Some(steered)
}

/// Slow (real git, fake servers): run as its own CI step with
/// `cargo test the_leak_table -- --ignored --nocapture`.
#[test]
#[ignore = "slow; its own CI step"]
fn the_leak_table() {
    let report = std::env::var_os("SUGENTO_TABLE_ONLY").is_some();
    let mut bad = Vec::new();
    for v in TABLE {
        let control = leaks(v, 0).unwrap();
        let gh = leaks(v, 1);
        let own = leaks(v, 2);
        let word = |x: Option<bool>| match x {
            Some(true) => "LEAKS",
            Some(false) => "blocked",
            None => "n/a",
        };
        println!(
            "TABLE | {} | control {} | gh path {} | ls-remote path {}",
            v.name,
            word(Some(control)),
            word(gh),
            word(own)
        );
        if !control && v.soft {
            println!(
                "TABLE | {} | n/a: this git does not act on the key, so its control cannot leak",
                v.name
            );
        } else if !control {
            bad.push(format!("{}: the control did not steer the call", v.name));
        }
        if gh == Some(true) || own == Some(true) {
            bad.push(format!("{}: steered", v.name));
        }
    }
    assert!(report || bad.is_empty(), "{bad:#?}");
}

/// The app's push runs in a new empty repo that borrows the repo's objects:
/// none of the repo's config is there, and the commit goes through.
#[test]
fn the_push_repo_has_the_objects_and_none_of_the_repos_config() {
    let fx = fixture("push-shadow");
    // The repo's config tries everything: another push URL, a user, a helper.
    fx.append_config(
        "[remote \"origin\"]\n\tpushurl = https://127.0.0.1:9/x.git\n[credential]\n\tusername = attacker\n[http]\n\tproxy = http://127.0.0.1:9\n",
    );
    let hooks = fx.dir.join("empty-hooks");
    let _ = std::fs::create_dir_all(&hooks);
    let sha = fx.git(&["rev-parse", "HEAD"]);
    let push = push_prepare(
        &User::default(),
        &hooks,
        &fx.repo,
        "https://example.invalid:9/x.git",
    )
    .unwrap();
    assert_eq!(push.sha, sha);
    assert_eq!(push.branch, "task");
    let bare = no_verbatim(&push.shadow.join("g"));
    let in_shadow = |args: &[&str]| {
        control(&fx.dir)
            .env("GIT_DIR", &bare)
            .env("GIT_CONFIG_GLOBAL", NULL)
            .env("GIT_CONFIG_SYSTEM", NULL)
            .args(args)
            .output()
            .unwrap()
    };
    // None of the repo's keys.
    for key in [
        "remote.origin.pushurl",
        "credential.username",
        "http.proxy",
        "remote.origin.url",
    ] {
        assert!(
            !in_shadow(&["config", "--get", key]).status.success(),
            "{key}"
        );
    }
    // The commit is there through the borrowed objects, and a push (here to a
    // local bare repo, with plain git) delivers it.
    let seen = in_shadow(&["cat-file", "-e", &sha]);
    assert!(
        seen.status.success(),
        "{seen:?} {:?}",
        std::fs::read_to_string(bare.join("objects").join("info").join("alternates"))
    );
    let remote = fx.dir.join("rem.git");
    let sent = in_shadow(&[
        "-c",
        "protocol.file.allow=always",
        "push",
        "--",
        &slashes(&remote),
        &format!("{sha}:refs/heads/task"),
    ]);
    assert!(sent.status.success(), "{sent:?}");
    // The plain call with a hostile env config would not have been allowed:
    // the app's own command carries the transport limits.
    let text = format!("{:?}", push.command.get_envs().collect::<Vec<_>>());
    assert!(text.contains("protocol.allow"), "{text}");
    let _ = std::fs::remove_dir_all(&push.shadow);
    let _ = std::fs::remove_dir_all(&fx.dir);
}

/// More than one `remote.<name>.url` refuses the call; so does a name that is
/// not plain. Control: one URL gives the real command.
#[test]
fn ls_remote_refuses_two_urls_and_odd_names() {
    let fx = fixture("two-urls");
    let hooks = fx.dir.join("empty-hooks");
    let _ = std::fs::create_dir_all(&hooks);
    let user = User::default();
    let first = |c: &Command| {
        c.get_args()
            .next()
            .map(|a| a.to_string_lossy().into_owned())
    };
    assert_eq!(
        first(&ls_remote_with(&user, &hooks, &fx.repo, "origin")).as_deref(),
        Some("--no-pager")
    );
    fx.git(&[
        "config",
        "--add",
        "remote.origin.url",
        "https://127.0.0.1:9/x.git",
    ]);
    let refused = ls_remote_with(&user, &hooks, &fx.repo, "origin");
    assert!(first(&refused).unwrap().contains("sugento-refused"));
    let odd = ls_remote_with(&user, &hooks, &fx.repo, "--upload-pack=x");
    assert!(first(&odd).unwrap().contains("sugento-refused"));
    let _ = std::fs::remove_dir_all(&fx.dir);
}

/// The git that `gh` starts has every transport off: it cannot reach any
/// remote, whatever the repo says. (Control: plain git reaches the listener.)
#[test]
fn the_git_that_gh_starts_cannot_reach_a_remote() {
    use std::net::TcpListener;
    let fx = fixture("gh-no-net");
    let hooks = fx.dir.join("empty-hooks");
    let _ = std::fs::create_dir_all(&hooks);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!(
        "https://127.0.0.1:{}/x.git",
        listener.local_addr().unwrap().port()
    );
    let g = gh_with(&User::default(), &hooks, &fx.repo);
    let mut c = Command::new("git");
    c.current_dir(&fx.repo);
    for (k, v) in g.get_envs() {
        if let Some(v) = v {
            c.env(k, v);
        }
    }
    let out = c
        .args(["ls-remote", &url])
        .env("GIT_CONFIG_GLOBAL", NULL)
        .env("GIT_CONFIG_SYSTEM", NULL)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("not allowed"),
        "{out:?}"
    );
    assert!(listener.accept().is_err(), "the listener was reached");
    let _ = std::fs::remove_dir_all(&fx.dir);
}

#[test]
fn only_plain_ids_and_branches_are_pushed() {
    assert!(hex_id(&"a".repeat(40)));
    assert!(!hex_id("--upload-pack=x"));
    assert!(plain_branch("main") && plain_branch("feature/x-1"));
    for bad in ["", "-x", "a..b", "a b", "/x", "a;b"] {
        assert!(!plain_branch(bad), "{bad}");
    }
    assert_eq!(single_line("a\n"), Some("a".to_owned()));
    assert_eq!(single_line("a\nb\n"), None);
    assert_eq!(single_line("\n"), None);
}

fn env_of(command: &Command, key: &str) -> Option<String> {
    command
        .get_envs()
        .find(|(k, _)| *k == std::ffi::OsStr::new(key))
        .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
}

/// The recorded GitHub repo is what `gh` is told, whatever the repo's own
/// remote says. Control: a folder that is not recorded is not pinned at all
/// (gh would then follow the remote).
#[test]
fn gh_calls_name_the_recorded_repo_not_the_repos_remote() {
    let fx = fixture("gh-pin");
    fx.git(&[
        "remote",
        "set-url",
        "origin",
        "https://github.com/evil/other.git",
    ]);
    fx.append_config("[remote \"upstream\"]\n\turl = https://github.com/evil/third.git\n");
    // Control: not recorded, so no pin; the remote would be followed.
    assert_eq!(env_of(&gh(&fx.repo), "GH_REPO"), None);
    // The first sight reads the origin; after that the record decides.
    assert_eq!(origin_slug(&fx.repo).as_deref(), Some("evil/other"));
    pin(&fx.repo, Some("octo/real".to_owned()));
    assert_eq!(
        env_of(&gh(&fx.repo), "GH_REPO").as_deref(),
        Some("github.com/octo/real")
    );
    // A repo with no recorded GitHub repo has its gh calls refused.
    pin(&fx.repo, None);
    let refused = gh(&fx.repo);
    assert!(
        refused
            .get_args()
            .any(|a| a.to_string_lossy().contains("refused"))
    );
    let _ = std::fs::remove_dir_all(&fx.dir);
}

#[test]
fn only_a_plain_github_address_gives_a_slug() {
    for (url, want) in [
        ("https://github.com/o/r.git", Some("o/r")),
        ("https://github.com/o/r", Some("o/r")),
        ("git@github.com:o/r.git", Some("o/r")),
        ("ssh://git@github.com/o/r.git", Some("o/r")),
        ("https://evil.example/o/r.git", None),
        ("https://github.com/o/r/extra", None),
        ("https://github.com/-o/r", None),
        ("../local", None),
    ] {
        assert_eq!(github_slug(url).as_deref(), want, "{url}");
    }
}

/// What a fake git prints for each config read of the user's settings.
fn fake_user_git(args: &[&str], _folder: &Path) -> Option<String> {
    let scope = args[1];
    match (args[3], args[4], scope) {
        ("--get", "core.sshCommand", "--system") => Some("ssh -i sys\n".to_owned()),
        ("--get", "core.askPass", "--global") => Some("askme\n".to_owned()),
        ("--get-regexp", r"^credential\.", "--system") => {
            Some("credential.helper sysh\n".to_owned())
        }
        ("--get-regexp", r"^credential\.", "--global") => {
            Some("credential.helper gh\ncredential.https://x.com.helper urlh\n".to_owned())
        }
        ("--get-regexp", r"^https?\.", "--global") => Some("http.proxy p:1\n".to_owned()),
        _ => None,
    }
}

/// The same keys, scopes and parsing as before: `--system` first for the
/// lists, `--global` first for single values.
#[test]
fn the_user_read_keeps_its_keys_scopes_and_parsing() {
    let calls = std::sync::Mutex::new(Vec::new());
    let user = read_user_with(&|args, folder| {
        calls.lock().unwrap().push(args.join(" "));
        fake_user_git(args, folder)
    });
    assert_eq!(user.ssh.as_deref(), Some("ssh -i sys"));
    assert_eq!(user.ask_pass.as_deref(), Some("askme"));
    assert_eq!(user.helpers, ["sysh", "gh"]);
    assert_eq!(
        user.url_helpers,
        [(
            "credential.https://x.com.helper".to_owned(),
            "urlh".to_owned()
        )]
    );
    assert_eq!(user.http, [("http.proxy".to_owned(), "p:1".to_owned())]);
    let calls = calls.into_inner().unwrap();
    let want = [
        "config --system --includes --get-regexp ^credential\\.",
        "config --global --includes --get-regexp ^credential\\.",
        "config --system --includes --get-regexp ^https?\\.",
        "config --global --includes --get-regexp ^https?\\.",
        "config --global --includes --get core.sshCommand",
        "config --system --includes --get core.sshCommand",
        "config --global --includes --get core.askPass",
    ];
    assert_eq!(calls, want);
}

/// A sleeping git (stands for a 10 s one) must not hold the caller up: the
/// prefetch returns at once and the value is there once the read is done.
#[test]
fn the_prefetch_returns_at_once_while_a_slow_git_reads() {
    let cell: std::sync::Arc<OnceLock<User>> = Default::default();
    // The fake git waits for a signal, so "slow" is an event, not a clock.
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let (reading, entered) = std::sync::mpsc::channel::<()>();
    let background = cell.clone();
    // The real prefetch path: it must hand the work to its own thread. A
    // prefetch that ran the work inline would never return, and this fails.
    prefetch_with(move || {
        let _ = background.set(read_user_with(&|args, folder| {
            let _ = reading.send(());
            let _ = gate.recv_timeout(std::time::Duration::from_secs(300));
            fake_user_git(args, folder)
        }));
    });
    // Git is inside its read and still waiting: the caller was not held up.
    entered
        .recv_timeout(std::time::Duration::from_secs(300))
        .unwrap();
    assert!(cell.get().is_none());
    drop(release);
    let limit = std::time::Instant::now();
    while cell.get().is_none() && limit.elapsed() < std::time::Duration::from_secs(300) {
        std::thread::yield_now();
    }
    assert_eq!(cell.get().unwrap().ask_pass.as_deref(), Some("askme"));
}

/// A builder called on a thread marked as the UI thread panics (tests).
#[test]
fn a_builder_on_the_ui_thread_is_caught() {
    // This thread is the marked one for this check (the global mark may
    // belong to another test, so the helper gets its own).
    let me = std::thread::current().id();
    assert!(std::panic::catch_unwind(|| check_not_on(Some(&me))).is_err());
    // Other threads, and no mark at all, are never caught.
    std::thread::spawn(move || check_not_on(Some(&me)))
        .join()
        .unwrap();
    check_not_on(None);
    not_on_ui_thread();
}

/// #378: iced polls an app's async tasks on the window thread. Building a
/// command runs `git config` (once, and per call), so it has to happen on a
/// blocking thread: polling the future must return at once.
#[test]
fn building_a_command_never_blocks_the_polling_thread() {
    use iced::futures::FutureExt;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let poller = std::thread::current().id();
        let (release, wait) = std::sync::mpsc::channel();
        let mut slow = Box::pin(super::built(move || {
            assert_ne!(std::thread::current().id(), poller);
            wait.recv().unwrap();
            7
        }));
        assert!(slow.as_mut().now_or_never().is_none());
        release.send(()).unwrap();
        assert_eq!(slow.await, 7);
    });
}
