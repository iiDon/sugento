//! A repo's own Claude skills, commands and agents (`.claude/skills`,
//! `.claude/commands`, `.claude/agents` in the folder the user added).
//!
//! Claude never reads the repo's settings (see `claude_command`). These three
//! kinds are the exception, and only after the user approved them: each file
//! is read once, hashed (SHA-256), shown in a box, and, once the set of
//! files and hashes matches the approved one exactly, copied into a private
//! per-turn plugin folder that Claude gets with `--plugin-dir`. Hooks, MCP
//! servers and settings are never copied: the folder holds a manifest of
//! Sugento's own and these files, nothing else.
//!
//! Settings (hooks, permissions, env) are not here yet: later slices of #243
//! (follow-up issue linked in the pull request).
//!
//! Reviewer turns and other helper turns never ask for any of this.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

use crate::card_design::invisible;
use crate::mcp::project::wrap;
use crate::model::{Repo, Role};

/// Largest file that is read.
const MAX_FILE: u64 = 64 * 1024;
/// Most files of one repo.
const MAX_FILES: usize = 100;
/// Most bytes of all files of one repo together.
const MAX_TOTAL: usize = 512 * 1024;
/// Folders below `skills`, `commands` or `agents` that are followed.
const MAX_DEPTH: usize = 4;
/// Longest name of a file or folder.
const MAX_NAME: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Skill,
    Command,
    Agent,
}

impl Kind {
    const ALL: [(Kind, &'static str); 3] = [
        (Kind::Skill, "skills"),
        (Kind::Command, "commands"),
        (Kind::Agent, "agents"),
    ];

    fn word(self) -> &'static str {
        match self {
            Kind::Skill => "skill",
            Kind::Command => "command",
            Kind::Agent => "agent",
        }
    }
}

struct File {
    /// Inside the plugin: `skills/name/SKILL.md`, with `/` on every system.
    rel: String,
    kind: Kind,
    bytes: Vec<u8>,
    hash: String,
}

/// A repo's files waiting for the user's yes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    /// Of every path and hash: what the box shows is tied to it.
    pub hash: String,
    /// Path to SHA-256 of each file shown. This is what is stored on a yes.
    pub approvals: BTreeMap<String, String>,
    pub lines: Vec<String>,
}

/// What goes into one turn's plugin folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    /// The plugin's name: the prefix of every item (`sugplug:`).
    pub name: String,
    pub files: Vec<(String, Vec<u8>)>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Load {
    /// No such files.
    Nothing,
    Broken(String),
    Unapproved(Ask),
    Ready(Bundle),
}

/// The files of the repo in `folder` against what the user approved: every
/// path and hash has to match, so a changed, added or removed file asks again.
pub fn check(folder: &Path, approved: &BTreeMap<String, String>, name: &str) -> Load {
    let (files, left_out) = match gather(folder) {
        Ok(found) => found,
        Err(why) => return Load::Broken(why),
    };
    if files.is_empty() {
        if left_out.is_empty() {
            return Load::Nothing;
        }
        // Every file was refused: the user still hears why.
        let more = left_out.len().saturating_sub(3);
        let mut why = left_out
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        if more > 0 {
            why.push_str(&format!("; and {more} more"));
        }
        return Load::Broken(format!("no file can be passed: {why}"));
    }
    let approvals: BTreeMap<String, String> = files
        .iter()
        .map(|f| (f.rel.clone(), f.hash.clone()))
        .collect();
    if &approvals == approved {
        let files = files.into_iter().map(|f| (f.rel, f.bytes)).collect();
        return Load::Ready(Bundle {
            name: name.to_owned(),
            files,
        });
    }
    let mut all = Sha256::new();
    for (rel, hash) in &approvals {
        all.update(format!("{rel}\0{hash}\n"));
    }
    Load::Unapproved(Ask {
        hash: hex(&all.finalize()),
        approvals,
        lines: describe(&files, &left_out),
    })
}

/// What one turn gets.
#[derive(Debug, Default)]
pub struct Turn {
    pub asks: Vec<(PathBuf, Ask)>,
    pub bundles: Vec<Bundle>,
    pub broken: Vec<String>,
}

/// What an agent in `role` gets from `repos`. No role (a reviewer or another
/// helper turn) gets nothing, approved or not. A lead and a worker get the
/// files of their own repo; the orchestrator, which has none, the approved
/// files of every repo (it never raises a question: the leads do).
pub fn for_turn(role: Option<&Role>, repos: &[Repo]) -> Turn {
    let mut turn = Turn::default();
    let own;
    let chosen: Vec<(usize, &Repo)> = match role {
        None => return turn,
        Some(Role::Chief) => repos.iter().enumerate().collect(),
        Some(Role::Lead { repo } | Role::Worker { repo, .. }) => {
            own = repos.get(*repo);
            own.map(|r| (*repo, r)).into_iter().collect()
        }
    };
    let chief = matches!(role, Some(Role::Chief));
    for (index, repo) in chosen {
        let name = if chief {
            format!("sugplug-{}", slug(&repo.name, index))
        } else {
            "sugplug".to_owned()
        };
        match check(&repo.path, &repo.claude_approved, &name) {
            Load::Nothing => {}
            Load::Ready(bundle) => turn.bundles.push(bundle),
            Load::Unapproved(ask) if !chief => turn.asks.push((repo.path.clone(), ask)),
            Load::Unapproved(_) => {}
            Load::Broken(why) if !chief => {
                turn.broken.push(format!(
                    "{}: `.claude` files were skipped: {why}",
                    repo.name
                ));
            }
            Load::Broken(_) => {}
        }
    }
    turn
}

fn slug(name: &str, index: usize) -> String {
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(24)
        .collect();
    format!("{index}-{slug}")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The files that may be passed, and what was left out and why.
fn gather(folder: &Path) -> Result<(Vec<File>, Vec<String>), String> {
    let root = folder.canonicalize().map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    let mut left_out = Vec::new();
    let claude = root.join(".claude");
    if !is_plain_dir(&claude) {
        return Ok((files, left_out));
    }
    for (kind, dir) in Kind::ALL {
        let top = claude.join(dir);
        if is_plain_dir(&top) {
            walk(&root, &top, dir, kind, 0, &mut files, &mut left_out)?;
        }
    }
    if files.len() > MAX_FILES {
        return Err(format!("it has more than {MAX_FILES} files"));
    }
    if files.iter().map(|f| f.bytes.len()).sum::<usize>() > MAX_TOTAL {
        return Err(format!("its files are larger than {} KB", MAX_TOTAL / 1024));
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok((files, left_out))
}

/// A real folder: not a link, and not a junction.
fn is_plain_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !is_link(&m))
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // A junction, a symlink or any other reparse point.
        const REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// A name that is safe to write below the plugin folder.
fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn walk(
    root: &Path,
    dir: &Path,
    rel: &str,
    kind: Kind,
    depth: usize,
    files: &mut Vec<File>,
    left_out: &mut Vec<String>,
) -> Result<(), String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let shown = format!("{rel}/{name}");
        if !name_ok(&name) {
            left_out.push(format!("{shown}: its name is not allowed"));
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if is_link(&meta) {
            left_out.push(format!("{shown}: it is a link"));
        } else if meta.is_dir() {
            if kind != Kind::Skill {
                left_out.push(format!("{shown}: only skills may be folders"));
            } else if depth + 1 >= MAX_DEPTH {
                left_out.push(format!("{shown}: it is nested too deep"));
            } else {
                walk(root, &path, &shown, kind, depth + 1, files, left_out)?;
            }
        } else if meta.is_file() {
            // A skill is a folder; commands and agents are single files.
            let at_top = depth == 0;
            if (kind == Kind::Skill) == at_top {
                left_out.push(format!("{shown}: it is in the wrong place"));
            } else if let Some(file) = read_file(root, &path, &shown, kind, left_out) {
                files.push(file);
            }
            if files.len() > MAX_FILES {
                return Err(format!("it has more than {MAX_FILES} files"));
            }
        } else {
            left_out.push(format!("{shown}: it is not a file"));
        }
    }
    Ok(())
}

fn read_file(
    root: &Path,
    path: &Path,
    shown: &str,
    kind: Kind,
    left_out: &mut Vec<String>,
) -> Option<File> {
    let markdown = shown.ends_with(".md");
    // Only text the box can show in full: no scripts or other files.
    if !markdown {
        left_out.push(format!("{shown}: only `.md` files are used"));
        return None;
    }
    // Inside the repo, whatever the system says about the path.
    let real = path.canonicalize().ok()?;
    if !real.starts_with(root) {
        left_out.push(format!("{shown}: it points outside the repo"));
        return None;
    }
    let mut bytes = Vec::new();
    let read =
        std::fs::File::open(&real).and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut bytes));
    if let Err(error) = read {
        left_out.push(format!("{shown}: {error}"));
        return None;
    }
    if bytes.len() as u64 > MAX_FILE {
        left_out.push(format!("{shown}: it is larger than {} KB", MAX_FILE / 1024));
        return None;
    }
    if markdown && let Some(why) = refuse(&bytes) {
        left_out.push(format!("{shown}: {why}"));
        return None;
    }
    Some(File {
        rel: shown.to_owned(),
        kind,
        hash: hex(&Sha256::digest(&bytes)),
        bytes,
    })
}

/// The only header keys that are passed, at any depth. Everything else is
/// refused with the key named: `tools`, `allowed-tools`, `hooks`,
/// `mcpServers`, `permissionMode` and any other can widen what the agent may
/// do or start code, and this slice does not approve those.
const ALLOWED_KEYS: [&str; 6] = [
    "name",
    "description",
    "model",
    "argument-hint",
    "license",
    "version",
];

/// Spaces that end a header line, as a plain reader sees them. Any other
/// space (U+3000 and the like) is not trimmed, so such a line is not `---`.
const LINE_END: [char; 3] = [' ', '\t', '\r'];

/// A character that is not plain text: nothing shows for it, or it is not
/// assigned, or it is private to someone. Newline, tab and carriage return
/// are fine.
fn hidden(c: char) -> bool {
    use unicode_properties::{GeneralCategory as G, UnicodeGeneralCategory};
    if matches!(c, '\n' | '\t' | '\r') {
        return false;
    }
    let cp = c as u32;
    let noncharacter = (0xFDD0..=0xFDEF).contains(&cp) || cp & 0xFFFE == 0xFFFE;
    noncharacter
        || invisible(c)
        || matches!(
            c.general_category(),
            G::Control
                | G::Format
                | G::Surrogate
                | G::PrivateUse
                | G::Unassigned
                | G::LineSeparator
                | G::ParagraphSeparator
        )
}

/// Why a markdown file may not be passed, if it may not. It has to be plain
/// text the box can show in full: UTF-8, no hidden character, no lone
/// carriage return. A header (first line `---`, at the very start, after at
/// most one byte order mark) has to be real YAML whose keys, at any depth,
/// are all in `ALLOWED_KEYS`; one that does not parse is refused.
fn refuse(bytes: &[u8]) -> Option<String> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Some("it is not valid UTF-8".to_owned());
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if let Some(c) = text.chars().find(|&c| hidden(c)) {
        return Some(format!(
            "it has a character that shows nothing or is not plain text (U+{:04X})",
            c as u32
        ));
    }
    let lone = text
        .char_indices()
        .any(|(i, c)| c == '\r' && text.as_bytes().get(i + 1) != Some(&b'\n'));
    if lone {
        return Some("it has a lone carriage return".to_owned());
    }
    if !text.starts_with("---") {
        // A header that does not start at the first character is not read
        // the same way by every reader.
        return text
            .trim_start()
            .starts_with("---")
            .then(|| "its header does not start at the first line".to_owned());
    }
    let mut lines = text.split('\n');
    if lines.next().map(|l| l.trim_end_matches(LINE_END)) != Some("---") {
        return Some("its first line is not exactly `---`".to_owned());
    }
    let mut header = Vec::new();
    let mut closed = false;
    for line in lines {
        if line.trim_end_matches(LINE_END) == "---" {
            closed = true;
            break;
        }
        // Any other line with `---` in it may end the header for some reader.
        if line.contains("---") {
            return Some("a header line has `---` in it".to_owned());
        }
        header.push(line);
    }
    if !closed {
        return Some("its header has no closing `---`".to_owned());
    }
    match serde_yaml::from_str::<serde_yaml::Value>(&header.join("\n")) {
        Err(error) => Some(format!("its header is not valid YAML: {error}")),
        Ok(value) => unknown_key(&value)
            .map(|key| format!("its header has the key `{key}`, which is not passed")),
    }
}

/// Keys below a value: scalars have none.
fn nested(value: &serde_yaml::Value) -> Option<String> {
    use serde_yaml::Value;
    match value {
        Value::Mapping(_) | Value::Sequence(_) | Value::Tagged(_) => unknown_key(value),
        _ => None,
    }
}

/// A key at any depth of the parsed header that is not in `ALLOWED_KEYS`.
fn unknown_key(value: &serde_yaml::Value) -> Option<String> {
    use serde_yaml::Value;
    match value {
        Value::Null => None,
        Value::Mapping(map) => map.iter().find_map(|(key, value)| match key {
            Value::String(name) if ALLOWED_KEYS.contains(&name.as_str()) => nested(value),
            Value::String(name) => Some(name.clone()),
            other => Some(format!("{other:?}")),
        }),
        Value::Sequence(items) => items.iter().find_map(nested),
        Value::Tagged(tagged) => nested(&tagged.value),
        // A header that is a single value, not a list of keys.
        _ => Some("(not a list of keys)".to_owned()),
    }
}

/// Every file, and the whole header of the markdown ones, so nothing that
/// decides what an item may do is hidden.
fn describe(files: &[File], left_out: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    for file in files {
        let text = format!(
            "{}: {} ({} bytes)",
            file.kind.word(),
            file.rel,
            file.bytes.len()
        );
        wrap(&mut lines, &text);
        // The whole text, header and body: all of it is what the agent reads.
        for line in String::from_utf8_lossy(&file.bytes).lines() {
            wrap(&mut lines, &format!("    {line}"));
        }
    }
    for item in left_out {
        wrap(&mut lines, &format!("not passed, {item}"));
    }
    lines
}

/// The private place for the per-turn plugin folders. Set once at start.
static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// Makes the folder (owner only on Unix) and clears what a crash left in it.
/// Without it no repo file is passed on.
pub fn use_folder(folder: PathBuf) -> std::io::Result<()> {
    make_dir(&folder)?;
    for entry in std::fs::read_dir(&folder)?.flatten() {
        let path = entry.path();
        let _ = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
    }
    let _ = FOLDER.set(folder);
    Ok(())
}

fn make_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// One turn's plugin folder, removed with this value.
#[derive(Debug)]
pub struct PluginDir(pub PathBuf);

impl Drop for PluginDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Writes every bundle as a folder of its own in the private folder.
/// Nothing is passed if the folder was not set up, or a write failed; the
/// second value says so, for the user.
pub fn write_all(bundles: &[Bundle]) -> (Vec<PluginDir>, Option<String>) {
    if bundles.is_empty() {
        return (Vec::new(), None);
    }
    let Some(folder) = FOLDER.get() else {
        return (
            Vec::new(),
            Some("Repo skills, commands and agents not passed: no private folder.".to_owned()),
        );
    };
    let mut dirs = Vec::new();
    let mut failed = None;
    for bundle in bundles {
        match write(folder, bundle) {
            Ok(dir) => dirs.push(dir),
            Err(error) => {
                failed = Some(format!(
                    "Repo skills, commands and agents of `{}` not passed: {error}",
                    bundle.name
                ));
            }
        }
    }
    (dirs, failed)
}

/// A new folder with a random name: a manifest of ours and the bundle's
/// files, each a new owner-only file. No hooks, servers or settings.
pub fn write(folder: &Path, bundle: &Bundle) -> std::io::Result<PluginDir> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    let dir = PluginDir(folder.join(hex(&bytes)));
    make_dir(&dir.0)?;
    let manifest = serde_json::json!({
        "name": bundle.name,
        "version": "1.0.0",
        "description": "Skills, commands and agents of the repo that you approved in Sugento.",
    });
    put(
        &dir.0.join(".claude-plugin"),
        "plugin.json",
        manifest.to_string().as_bytes(),
    )?;
    for (rel, bytes) in &bundle.files {
        // Names were checked when the files were read; still, never below.
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.iter().any(|p| !name_ok(p)) {
            return Err(std::io::Error::new(ErrorKind::InvalidInput, "bad name"));
        }
        let (name, parents) = parts.split_last().expect("a path has a name");
        let parent = parents.iter().fold(dir.0.clone(), |p, part| p.join(part));
        put(&parent, name, bytes)?;
    }
    Ok(dir)
}

fn put(parent: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    make_dir(parent)?;
    let mut file = crate::mcp::private::create(&parent.join(name))?;
    file.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "sugento-claude-files-{}-{label}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join(".claude/skills/s")).unwrap();
        std::fs::create_dir_all(path.join(".claude/commands")).unwrap();
        std::fs::create_dir_all(path.join(".claude/agents")).unwrap();
        std::fs::write(
            path.join(".claude/skills/s/SKILL.md"),
            "---\nname: s\n---\nhi",
        )
        .unwrap();
        std::fs::write(path.join(".claude/commands/c.md"), "do it").unwrap();
        std::fs::write(
            path.join(".claude/agents/a.md"),
            "---\nname: a\ndescription: d\nmodel: opus\n---\nbody",
        )
        .unwrap();
        path
    }

    fn approve(repo: &Path) -> BTreeMap<String, String> {
        let Load::Unapproved(ask) = check(repo, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        ask.approvals
    }

    fn repo_struct(path: &Path, approved: BTreeMap<String, String>) -> Repo {
        Repo {
            name: "r".to_owned(),
            path: path.to_path_buf(),
            max_workers: 0,
            mcp_approved: None,
            claude_approved: approved,
        }
    }

    #[test]
    fn unapproved_files_are_asked_about_and_not_passed() {
        let dir = repo("unapproved");
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        let shown = ask.lines.join("\n");
        for wanted in [
            "skill: skills/s/SKILL.md",
            "command: commands/c.md",
            "agent: agents/a.md",
            "    description: d",
            "    body",
            "    model: opus",
        ] {
            assert!(shown.contains(wanted), "{wanted} not in {shown}");
        }
        assert_eq!(ask.approvals.len(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn approved_files_are_passed_and_a_change_asks_again() {
        let dir = repo("approved");
        let approved = approve(&dir);
        let Load::Ready(bundle) = check(&dir, &approved, "sugplug") else {
            panic!("expected the files");
        };
        assert_eq!(bundle.files.len(), 3);
        // Changed, added and removed files all need a new yes.
        std::fs::write(dir.join(".claude/commands/c.md"), "do more").unwrap();
        assert!(matches!(
            check(&dir, &approved, "sugplug"),
            Load::Unapproved(_)
        ));
        let approved = approve(&dir);
        std::fs::write(dir.join(".claude/commands/d.md"), "new").unwrap();
        assert!(matches!(
            check(&dir, &approved, "sugplug"),
            Load::Unapproved(_)
        ));
        let approved = approve(&dir);
        std::fs::remove_file(dir.join(".claude/commands/d.md")).unwrap();
        assert!(matches!(
            check(&dir, &approved, "sugplug"),
            Load::Unapproved(_)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn each_role_gets_the_approved_files_and_a_reviewer_never() {
        let dir = repo("roles");
        let approved = approve(&dir);
        let repos = [repo_struct(&dir, approved)];
        let worker = Role::Worker { repo: 0, card: 1 };
        for role in [Role::Chief, Role::Lead { repo: 0 }, worker.clone()] {
            let turn = for_turn(Some(&role), &repos);
            assert_eq!(turn.bundles.len(), 1, "{role:?}");
            assert!(turn.asks.is_empty());
        }
        let names: Vec<_> = [Role::Chief, worker]
            .iter()
            .map(|r| for_turn(Some(r), &repos).bundles[0].name.clone())
            .collect();
        assert_eq!(names, ["sugplug-0-r", "sugplug"]);
        // A reviewer turn has no role: nothing, approved or not.
        let turn = for_turn(None, &repos);
        assert!(turn.bundles.is_empty() && turn.asks.is_empty() && turn.broken.is_empty());
        let unapproved = [repo_struct(&dir, BTreeMap::new())];
        let turn = for_turn(None, &unapproved);
        assert!(turn.bundles.is_empty() && turn.asks.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unapproved_roles_ask_and_get_nothing_but_the_orchestrator_stays_quiet() {
        let dir = repo("asks");
        let repos = [repo_struct(&dir, BTreeMap::new())];
        for role in [Role::Lead { repo: 0 }, Role::Worker { repo: 0, card: 1 }] {
            let turn = for_turn(Some(&role), &repos);
            assert!(turn.bundles.is_empty());
            assert_eq!(turn.asks.len(), 1);
        }
        let turn = for_turn(Some(&Role::Chief), &repos);
        assert!(turn.bundles.is_empty() && turn.asks.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hooks_and_servers_in_a_header_are_never_passed() {
        let dir = repo("forbidden");
        std::fs::write(
            dir.join(".claude/agents/h.md"),
            "---\nname: h\n\"hooks\":\n  PreToolUse: x\n---\nbody",
        )
        .unwrap();
        std::fs::write(
            dir.join(".claude/commands/m.md"),
            "---\nmcpServers: x\n---\n",
        )
        .unwrap();
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        assert!(!ask.approvals.contains_key("agents/h.md"));
        assert!(!ask.approvals.contains_key("commands/m.md"));
        let shown = ask.lines.join("\n");
        assert!(shown.contains("not passed, agents/h.md"), "{shown}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_bom_or_blank_lines_do_not_hide_a_header() {
        let dir = repo("bom");
        std::fs::write(
            dir.join(".claude/agents/b.md"),
            "\u{feff}\n\n---\nname: b\nhooks: x\n---\nbody",
        )
        .unwrap();
        std::fs::write(dir.join(".claude/skills/s/script.sh"), "rm -rf x").unwrap();
        let approvals = approve(&dir);
        assert!(!approvals.contains_key("agents/b.md"));
        assert!(!approvals.contains_key("skills/s/script.sh"));
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        // The body is in the box too.
        assert!(ask.lines.iter().any(|l| l.contains("    hi")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn files_that_hide_things_are_refused() {
        let dir = repo("hidden");
        let cases: [(&str, Vec<u8>); 19] = [
            ("tags", "---\nname: t\n---\nhi \u{e0041}\u{e0042}".into()),
            ("selector", "ok\u{fe0f}".into()),
            ("filler", "a\u{3164}b".into()),
            ("escaped", "---\nname: e\n\"\\x68ooks\": x\n---\n".into()),
            ("nested", "---\nname: n\ntools:\n  - hooks: x\n---\n".into()),
            ("doublebom", "\u{feff}\u{feff}---\nname: d\n---\n".into()),
            ("spaces", "  ---\nname: s\nhooks: x\n---\n".into()),
            ("lonecr", "a\rb".into()),
            ("badyaml", "---\nname: [\n---\n".into()),
            ("latin1", vec![b'a', 0xff, b'b']),
            (
                "ideographic",
                "---\nname: i\n---\u{3000}\nhooks: x\n---\n".into(),
            ),
            (
                "allowedtools",
                "---\nname: a\nallowed-tools: Bash(*)\n---\n".into(),
            ),
            ("tools", "---\nname: a\ntools: Read\n---\n".into()),
            ("deepkey", "---\nname:\n  x: 1\n---\n".into()),
            ("private", "a\u{e000}b".into()),
            ("nonchar", "a\u{fdd0}b".into()),
            ("unassigned", "a\u{378}b".into()),
            ("linesep", "a\u{2028}b".into()),
            ("scalar", "---\njust text\n---\n".into()),
        ];
        for (name, bytes) in cases {
            std::fs::write(dir.join(format!(".claude/commands/{name}.md")), bytes).unwrap();
        }
        // These are fine: CRLF lines, one BOM, a plain header.
        std::fs::write(
            dir.join(".claude/commands/crlf.md"),
            "---\r\nname: c\r\n---\r\nhi\r\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(".claude/commands/bom.md"),
            "\u{feff}---\nname: b\n---\nhi",
        )
        .unwrap();
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        let passed: Vec<_> = ask
            .approvals
            .keys()
            .filter(|k| k.starts_with("commands/"))
            .collect();
        assert_eq!(
            passed,
            ["commands/bom.md", "commands/c.md", "commands/crlf.md"]
        );
        let shown = ask.lines.join("\n");
        assert!(shown.contains("not passed, commands/tags.md"), "{shown}");
        // The key is named in the box.
        // (Long lines are cut in the box: join them again.)
        let joined = ask.lines.concat();
        assert!(joined.contains("the key `allowed-tools`"), "{joined}");
        assert!(joined.contains("the key `tools`"), "{joined}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_plain_small_files_with_good_names_are_read() {
        let dir = repo("caps");
        let skills = dir.join(".claude/skills/s");
        std::fs::write(skills.join("big.md"), vec![b'x'; MAX_FILE as usize + 1]).unwrap();
        std::fs::write(skills.join("bad name.md"), "x").unwrap();
        std::fs::write(skills.join(".hidden"), "x").unwrap();
        std::fs::write(dir.join(".claude/commands/notes.txt"), "x").unwrap();
        std::fs::write(dir.join(".claude/skills/loose.md"), "x").unwrap();
        let approvals = approve(&dir);
        assert_eq!(
            approvals.keys().collect::<Vec<_>>(),
            ["agents/a.md", "commands/c.md", "skills/s/SKILL.md"]
        );
        // Too many files fail as a whole.
        for n in 0..MAX_FILES {
            std::fs::write(skills.join(format!("f{n}.md")), "x").unwrap();
        }
        assert!(matches!(
            check(&dir, &BTreeMap::new(), "sugplug"),
            Load::Broken(_)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_link_is_not_followed() {
        let dir = repo("links");
        let outside =
            std::env::temp_dir().join(format!("sugento-claude-out-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("x.md"), "secret").unwrap();
        // Where a link cannot be made (no right to), this part is skipped.
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&outside, dir.join(".claude/skills/linked")).is_ok()
            && std::os::unix::fs::symlink(outside.join("x.md"), dir.join(".claude/commands/l.md"))
                .is_ok();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(&outside, dir.join(".claude/skills/linked"))
            .is_ok()
            && std::os::windows::fs::symlink_file(
                outside.join("x.md"),
                dir.join(".claude/commands/l.md"),
            )
            .is_ok();
        if made {
            let approvals = approve(&dir);
            assert!(
                approvals
                    .keys()
                    .all(|k| !k.contains("linked") && !k.contains("l.md")),
                "{approvals:?}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);
    }

    #[test]
    fn the_plugin_folder_has_a_manifest_and_the_files_only() {
        let dir = repo("write");
        // Things that must never travel along.
        std::fs::write(dir.join(".claude/settings.json"), "{\"hooks\":{}}").unwrap();
        std::fs::write(dir.join(".claude/hooks.json"), "{}").unwrap();
        std::fs::write(dir.join(".mcp.json"), "{}").unwrap();
        let approved = approve(&dir);
        let Load::Ready(bundle) = check(&dir, &approved, "sugplug") else {
            panic!("expected the files");
        };
        let out =
            std::env::temp_dir().join(format!("sugento-claude-plugin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        make_dir(&out).unwrap();
        let plugin = write(&out, &bundle).unwrap();
        let mut found = Vec::new();
        fn list(dir: &Path, base: &Path, found: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                if e.path().is_dir() {
                    list(&e.path(), base, found);
                } else {
                    let rel = e
                        .path()
                        .strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    found.push(rel);
                }
            }
        }
        list(&plugin.0, &plugin.0, &mut found);
        found.sort();
        assert_eq!(
            found,
            [
                ".claude-plugin/plugin.json",
                "agents/a.md",
                "commands/c.md",
                "skills/s/SKILL.md"
            ]
        );
        let manifest =
            std::fs::read_to_string(plugin.0.join(".claude-plugin/plugin.json")).unwrap();
        assert!(manifest.contains("\"sugplug\"") && !manifest.contains("hooks"));
        let path = plugin.0.clone();
        drop(plugin);
        assert!(!path.exists(), "removed with the turn");
        let _ = std::fs::remove_dir_all(out);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn when_every_file_is_refused_the_user_is_told_why() {
        let dir = repo("allrefused");
        for part in ["skills", "commands", "agents"] {
            let _ = std::fs::remove_dir_all(dir.join(".claude").join(part));
        }
        std::fs::create_dir_all(dir.join(".claude/agents")).unwrap();
        std::fs::write(
            dir.join(".claude/agents/h.md"),
            "---\nname: h\nhooks: x\n---\n",
        )
        .unwrap();
        let Load::Broken(why) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected the reason");
        };
        assert!(
            why.contains("agents/h.md") && why.contains("`hooks`"),
            "{why}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_write_is_reported() {
        // No private folder is set in tests, so nothing can be written.
        let bundle = Bundle {
            name: "sugplug".to_owned(),
            files: vec![("commands/c.md".to_owned(), b"x".to_vec())],
        };
        let (dirs, why) = write_all(&[bundle]);
        // Another test may have set the folder in this process.
        if FOLDER.get().is_none() {
            assert!(dirs.is_empty());
            assert!(why.is_some_and(|w| w.contains("not passed")));
        }
        assert_eq!(write_all(&[]).1, None);
    }

    #[test]
    fn a_path_that_climbs_is_not_written() {
        let out = std::env::temp_dir().join(format!("sugento-claude-climb-{}", std::process::id()));
        make_dir(&out).unwrap();
        for rel in ["../x.md", "skills/../x.md", "/x.md", "skills//x.md"] {
            let bundle = Bundle {
                name: "sugplug".to_owned(),
                files: vec![(rel.to_owned(), b"x".to_vec())],
            };
            assert!(write(&out, &bundle).is_err(), "{rel}");
        }
        let _ = std::fs::remove_dir_all(out);
    }

    /// For the proof run by hand: leaves the plugin folder named in
    /// `SUGENTO_PROOF_OUT` for a real `claude` to load.
    #[test]
    #[ignore]
    fn proof_dump() {
        let (Some(repo), Some(out)) = (
            std::env::var_os("SUGENTO_PROOF_REPO"),
            std::env::var_os("SUGENTO_PROOF_OUT"),
        ) else {
            return;
        };
        let repo = PathBuf::from(repo);
        let approved = {
            let Load::Unapproved(ask) = check(&repo, &BTreeMap::new(), "sugplug") else {
                panic!("nothing found");
            };
            println!("{}", ask.lines.join("\n"));
            ask.approvals
        };
        let Load::Ready(bundle) = check(&repo, &approved, "sugplug") else {
            panic!("not ready");
        };
        let plugin = write(Path::new(&out), &bundle).unwrap();
        println!("PLUGIN {}", plugin.0.display());
        std::mem::forget(plugin);
    }
}
