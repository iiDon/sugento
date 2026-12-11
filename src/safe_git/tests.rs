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

fn hardened(folder: &Path, network: bool) -> Command {
    let user = User::default();
    let hooks = folder.join("..").join("empty-hooks");
    let _ = std::fs::create_dir_all(&hooks);
    let local = read_local(folder, &user, &hooks);
    build(folder, &Setup::new(&user, &hooks, network, &local))
}

struct Fixture {
    dir: PathBuf,
    repo: PathBuf,
    marker: PathBuf,
}

/// A repo with one commit, a bare remote `origin` and a file `g` to add.
fn fixture(name: &str) -> Fixture {
    let dir = scratch(name);
    let repo = dir.join("repo");
    let remote = dir.join("rem.git");
    std::fs::create_dir(&repo).unwrap();
    let git = |folder: &Path, args: &[&str]| {
        let done = control(folder)
            .args(["-c", "user.email=a@b", "-c", "user.name=n"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", NULL)
            .env("GIT_CONFIG_SYSTEM", NULL)
            .output()
            .unwrap();
        assert!(done.status.success(), "{args:?}: {done:?}");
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
    fn append_config(&self, text: &str) {
        let config = self.repo.join(".git").join("config");
        let mut old = std::fs::read_to_string(&config).unwrap();
        old.push_str(text);
        std::fs::write(&config, old).unwrap();
    }
}

type Act = fn(&mut dyn FnMut(&[&str], &str));

/// One vector: with plain git the marker must appear (the control), with
/// the helper it must not.
fn vector(name: &str, network: bool, prepare: fn(&Fixture), act: Act) {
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
fn the_network_setup_refuses_other_transports() {
    let fx = fixture("proto");
    let local = hardened(&fx.repo, true)
        .args(["ls-remote", "origin"])
        .output()
        .unwrap();
    assert!(!local.status.success(), "a local-path remote was reached");
    let same = hardened(&fx.repo, false)
        .args(["ls-remote", "origin"])
        .output()
        .unwrap();
    assert!(same.status.success(), "a local call must still work");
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
    assert_eq!(value(&setup, "core.gitProxy"), [""]);
    assert_eq!(value(&setup, "credential.helper"), [""]);
    assert_eq!(value(&setup, "protocol.ext.allow"), ["never"]);
    assert_eq!(value(&setup, "protocol.file.allow"), ["user"]);
    let net = Setup::new(&User::default(), hooks, true, &Local::default());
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
    assert_eq!(find("GIT_PAGER").as_deref(), Some("cat"));
}

#[test]
fn the_users_own_setup_is_kept() {
    let user = User {
        ssh: Some("ssh -i key".into()),
        helpers: vec!["manager".into(), "store".into()],
        ask_pass: Some("askme".into()),
        git_proxy: Some("proxy".into()),
    };
    let setup = Setup::new(&user, Path::new("/h"), false, &Local::default());
    assert_eq!(value(&setup, "core.sshCommand"), ["ssh -i key"]);
    // Reset first, then the user's, in order.
    assert_eq!(value(&setup, "credential.helper"), ["", "manager", "store"]);
    assert_eq!(value(&setup, "core.askPass"), ["askme"]);
    assert_eq!(value(&setup, "core.gitProxy"), ["proxy"]);
}

#[test]
fn only_local_filters_and_url_helpers_are_blanked() {
    let local = parse_local(
        "filter.lfs.clean\nfilter.lfs.smudge\nfilter.x.y.process\ncore.x\ncredential.helper\ncredential.https://h.example.helper\ncredential.useHttpPath",
    );
    assert_eq!(local.filters, ["lfs", "x.y"]);
    assert_eq!(
        local.credential_keys,
        ["credential.https://h.example.helper"]
    );
    let setup = Setup::new(&User::default(), Path::new("/h"), false, &local);
    assert_eq!(value(&setup, "filter.lfs.clean"), [""]);
    assert_eq!(value(&setup, "filter.x.y.process"), [""]);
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
            // A program that comes from a variable could be git or gh: only
            // these files do it, and `setup.rs` sends git through the helper.
            let by_name = ["setup.rs", "update.rs", "main.rs"];
            let hidden = text.lines().any(|line| {
                line.contains("Command::new(")
                    && !line.contains("Command::new(\"")
                    && !line.contains("Command::new(\\\"")
            });
            if hidden && !by_name.contains(&name.as_str()) {
                bad("Command::new with a variable program");
            }
            if name == "setup.rs"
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
