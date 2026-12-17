//! Removes the build output (`target` and the repo's seed folder list) of a
//! worker folder that is finished. Ignored build output is never user work.
//! Everything here walks folders or runs git: never call it on the window
//! thread.

use std::path::{Path, PathBuf};

/// Is this a link or a junction?
fn is_link(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// The build folders of `worktree` that may be removed: named in `folders`,
/// present, not a link, inside the folder, ignored by git and with nothing
/// tracked in them. A refused name gives `Err` with the reason.
fn checked(repo: &Path, worktree: &Path, folders: &[String]) -> Result<Vec<PathBuf>, String> {
    let root = worktree
        .canonicalize()
        .map_err(|e| format!("folder: {e}"))?;
    if repo.canonicalize().is_ok_and(|r| r == root) {
        return Err("it is the main checkout".to_owned());
    }
    if !crate::keep::in_worktrees(repo, worktree)
        || !repo
            .parent()
            .and_then(|p| std::fs::symlink_metadata(p.join(".sugento-worktrees")).ok())
            .is_some_and(|m| m.is_dir() && !is_link(&m))
    {
        return Err("it is not in the worktrees folder".to_owned());
    }
    let mut found = Vec::new();
    for name in folders {
        let rel = crate::seed::validate(worktree, name)?;
        let full = worktree.join(&rel);
        let Ok(meta) = std::fs::symlink_metadata(&full) else {
            continue;
        };
        if is_link(&meta) || !meta.is_dir() {
            return Err(format!("{name:?} is a link or not a folder"));
        }
        if !full
            .canonicalize()
            .is_ok_and(|c| c.starts_with(&root) && c != root)
        {
            return Err(format!("{name:?} is not inside the folder"));
        }
        // Skip git entirely for ended workers with no remaining output.
        if found.is_empty() && !crate::seed::owns_worker(repo, worktree) {
            return Err("it is not a worker folder of this repo".to_owned());
        }
        let rel_text = rel.to_string_lossy().replace('\\', "/");
        if crate::keep::git(worktree, &["check-ignore", "-q", "--", &rel_text]).is_err() {
            return Err(format!("{name:?} is not ignored by git"));
        }
        let tracked = crate::keep::git(worktree, &["ls-files", "--", &rel_text])
            .map_err(|e| format!("git: {}", e.trim()))?;
        if !tracked.trim().is_empty() {
            return Err(format!("{name:?} holds tracked files"));
        }
        found.push(full);
    }
    Ok(found)
}

/// Bytes in a folder; links are counted as nothing and never followed.
pub fn size(dir: &Path) -> u64 {
    let mut total = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if is_link(&meta) {
            continue;
        }
        if meta.is_dir() {
            total += size(&entry.path());
        } else {
            total += meta.len();
        }
    }
    total
}

/// Removes the build folders of `worktree`; returns the bytes freed. The
/// caller made sure no turn and no seed copy runs there. A refused folder
/// stops the whole call with the reason; a folder that cannot be deleted
/// is reported after the others were tried.
pub fn clean(repo: &Path, worktree: &Path, folders: &[String]) -> Result<u64, String> {
    if crate::seed::running(worktree) {
        return Err("a seed copy is running there".to_owned());
    }
    let list = checked(repo, worktree, folders)?;
    let root = worktree
        .canonicalize()
        .map_err(|e| format!("folder: {e}"))?;
    let (mut freed, mut failed) = (0, Vec::new());
    for dir in list {
        let bytes = size(&dir);
        // Look once more, right before the delete: it must still be a real
        // folder inside the worker folder. The checked path is deleted, never
        // a freshly resolved one; std does not follow links inside it.
        let still_plain = std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && !is_link(&m))
            && dir.canonicalize().is_ok_and(|c| c.starts_with(&root));
        if !still_plain {
            failed.push(format!(
                "{}: changed while checking, left alone",
                dir.display()
            ));
            continue;
        }
        eprintln!(
            "sugento: removing build folder {}",
            dir.canonicalize().unwrap_or_else(|_| dir.clone()).display()
        );
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => freed += bytes,
            Err(e) => failed.push(format!("{}: {e}", dir.display())),
        }
    }
    eprintln!(
        "sugento: freed {freed} bytes of build output in {}",
        worktree.display()
    );
    if failed.is_empty() {
        Ok(freed)
    } else {
        Err(format!("build folder not cleaned ({})", failed.join("; ")))
    }
}

/// Bytes the build folders of these worker folders hold now.
pub fn usage(worktrees: &[(PathBuf, PathBuf, bool, Vec<String>)]) -> u64 {
    worktrees
        .iter()
        .flat_map(|(repo, tree, off, names)| {
            let folders = crate::seed::folders_from(repo, *off, names);
            checked(repo, tree, &folders).unwrap_or_default()
        })
        .map(|dir| size(&dir))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) {
        let mut all = vec!["-c", "user.name=t", "-c", "user.email=t@t"];
        all.extend_from_slice(args);
        crate::keep::git(dir, &all).unwrap();
    }

    /// repo + one worker folder in `.sugento-worktrees`, in a temp folder.
    fn setup(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("sugento-bc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        std::fs::create_dir(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.rs"), "x").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-q", "-m", "one"]);
        let work = base.join(".sugento-worktrees").join("w1");
        std::fs::create_dir_all(work.parent().unwrap()).unwrap();
        sh(
            &repo,
            &["worktree", "add", "-q", work.to_str().unwrap(), "-b", "w1"],
        );
        std::fs::create_dir_all(work.join("target/debug")).unwrap();
        std::fs::write(work.join("target/debug/big"), vec![0u8; 1000]).unwrap();
        std::fs::write(work.join("notes.txt"), "mine").unwrap();
        (base, repo, work)
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn removes_only_target() {
        let (base, repo, work) = setup("only");
        let freed = clean(&repo, &work, &names(&["target"])).unwrap();
        assert_eq!(freed, 1000);
        assert!(!work.join("target").exists());
        assert!(work.join("src/a.rs").exists());
        assert!(work.join("notes.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn another_repos_worker_is_neither_counted_nor_cleaned() {
        let (base, repo, work) = setup("other-repo");
        let other = base.join("other");
        std::fs::create_dir(&other).unwrap();
        sh(&other, &["init", "-q", "-b", "main"]);
        let folders = names(&["target"]);
        let count = |r: &Path| usage(&[(r.to_owned(), work.clone(), false, folders.clone())]);
        assert_eq!(count(&repo), 1000);
        assert_eq!(count(&other), 0);
        assert!(clean(&other, &work, &folders).is_err());
        assert!(work.join("target/debug/big").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn refuses_names_and_main_checkout() {
        let (base, repo, work) = setup("refuse");
        assert!(clean(&repo, &work, &names(&["../repo"])).is_err());
        let absolute = repo.to_string_lossy().into_owned();
        assert!(clean(&repo, &work, &[absolute]).is_err());
        std::fs::create_dir_all(repo.join("target")).unwrap();
        assert!(clean(&repo, &repo, &names(&["target"])).is_err());
        assert!(repo.join("target").exists());
        assert!(work.join("target").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn refuses_tracked_and_not_ignored() {
        let (base, repo, work) = setup("tracked");
        // `src` is tracked, not ignored.
        assert!(clean(&repo, &work, &names(&["src"])).is_err());
        assert!(work.join("src/a.rs").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn refuses_junction_out() {
        let (base, repo, work) = setup("junction");
        let outside = base.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), "k").unwrap();
        std::fs::remove_dir_all(work.join("target")).unwrap();
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(work.join("target"))
            .arg(&outside)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok);
        assert!(clean(&repo, &work, &names(&["target"])).is_err());
        assert!(outside.join("keep.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn seed_copy_blocks_removal() {
        let (base, repo, work) = setup("seed");
        let active = crate::seed::register(&work);
        assert!(crate::seed::running(&work));
        assert!(clean(&repo, &work, &names(&["target"])).is_err());
        assert!(work.join("target/debug/big").exists());
        drop(active);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn listing(base: &Path) -> String {
        fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.file_name().is_some_and(|n| n == ".git") {
                    continue;
                }
                let meta = std::fs::symlink_metadata(&p).unwrap();
                let rel = p.strip_prefix(base).unwrap().display().to_string();
                if is_link(&meta) {
                    out.push(format!("{rel}  [junction/link]"));
                } else if meta.is_dir() {
                    out.push(format!("{rel}/"));
                    walk(&p, base, out);
                } else {
                    out.push(rel);
                }
            }
        }
        let mut out = Vec::new();
        walk(base, base, &mut out);
        out.sort();
        out.join("\n")
    }

    /// Evidence run (#398): several fake workers as real worktrees of a temp
    /// repo. Ended ones are cleaned the way the app does; a running one is
    /// not in the list; a seed-copy one is refused. Listings go to
    /// `%TEMP%\smoke403`.
    #[cfg(windows)]
    #[test]
    #[ignore = "evidence run: writes %TEMP%\\smoke403; run with --ignored smoke_fake_workers"]
    fn smoke_fake_workers_before_and_after() {
        let (base, repo, ended) = setup("smoke");
        let wt = base.join(".sugento-worktrees");
        let mk = |name: &str| {
            let w = wt.join(name);
            sh(
                &repo,
                &["worktree", "add", "-q", w.to_str().unwrap(), "-b", name],
            );
            std::fs::create_dir_all(w.join("target")).unwrap();
            std::fs::write(w.join("target/marker.bin"), vec![1u8; 500]).unwrap();
            std::fs::write(w.join("untracked.txt"), "mine").unwrap();
            w
        };
        let running = mk("running");
        let seeding = mk("seeding");
        let evil = mk("evil");
        let decoy = base.join("decoy");
        std::fs::create_dir_all(&decoy).unwrap();
        std::fs::write(decoy.join("decoy.txt"), "keep").unwrap();
        std::fs::remove_dir_all(evil.join("target")).unwrap();
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(evil.join("target"))
            .arg(&decoy)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok);
        let out = std::env::temp_dir().join("smoke403");
        std::fs::create_dir_all(&out).unwrap();
        let before = listing(&base);
        std::fs::write(out.join("before.txt"), &before).unwrap();
        let _seed = crate::seed::register(&seeding);
        let names = names(&["target"]);
        let mut log = Vec::new();
        // Ended: w1 and evil, and the seeding one. `running` is not asked.
        for (label, tree) in [("w1", &ended), ("evil", &evil), ("seeding", &seeding)] {
            let r = clean(&repo, tree, &names);
            log.push(format!("{label}: {r:?}"));
        }
        let after = listing(&base);
        std::fs::write(out.join("after.txt"), &after).unwrap();
        std::fs::write(out.join("results.txt"), log.join("\n")).unwrap();
        assert!(!ended.join("target").exists());
        assert!(ended.join("src/a.rs").exists() && ended.join("notes.txt").exists());
        assert!(running.join("target/marker.bin").exists());
        assert!(seeding.join("target/marker.bin").exists());
        assert!(decoy.join("decoy.txt").exists());
        assert!(evil.join("target").exists());
        assert!(log[1].contains("Err") && log[2].contains("Err"), "{log:?}");
        let _ = std::fs::remove_dir_all(&base);
    }
}
