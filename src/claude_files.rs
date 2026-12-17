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
//! The repo's `.claude/settings.json` is read the same way (once, hashed,
//! shown, approved). Only its `hooks` and `env` are passed, in a private
//! per-turn file given with `--settings`; every other key is listed as not
//! passed. Permissions are a later slice of #243 (issue #278). Only a lead
//! and a worker get them: the orchestrator has no repo of its own.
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
    /// A script of `.claude/hooks`: copied only for approved hook commands.
    Hook,
}

impl Kind {
    const ALL: [(Kind, &'static str); 4] = [
        (Kind::Skill, "skills"),
        (Kind::Command, "commands"),
        (Kind::Agent, "agents"),
        (Kind::Hook, "hooks"),
    ];

    fn word(self) -> &'static str {
        match self {
            Kind::Skill => "skill",
            Kind::Command => "command",
            Kind::Agent => "agent",
            Kind::Hook => "hook script",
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
    /// It approves shell commands that run on this computer (hooks).
    pub commands: bool,
}

/// What goes into one turn's plugin folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    /// The plugin's name: the prefix of every item (`sugplug:`).
    pub name: String,
    pub files: Vec<(String, Vec<u8>)>,
    /// The generated settings (hooks and env) that were approved.
    pub settings: Option<Vec<u8>>,
    /// The approved scripts of `.claude/hooks` (`hooks/check.sh`): hook
    /// commands run the private copies of these, never the repo's own.
    pub hooks: Vec<(String, Vec<u8>)>,
}

/// Records whether checked copies of hook scripts were possible. Under
/// `hooks/`, so only a lead's approval covers it; not a valid file name.
const COPIES_KEY: &str = "hooks/?copies";

/// Records that the box showed permission rules. An approval from before
/// (hooks and env only) does not have it, so it asks again.
const RULES_KEY: &str = "hooks/?rules";

/// The key of the settings file among the approved files.
const SETTINGS: &str = "settings.json";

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
#[cfg(test)]
pub fn check(folder: &Path, approved: &BTreeMap<String, String>, name: &str) -> Load {
    check_for(folder, approved, name, true)
}

/// `with_settings` is false for the orchestrator: its approved set may name
/// the settings file (a lead approved it) but it never gets it.
fn check_for(
    folder: &Path,
    approved: &BTreeMap<String, String>,
    name: &str,
    with_settings: bool,
) -> Load {
    check_with(folder, approved, name, with_settings, copies_possible())
}

/// `copies`: whether checked copies of hook scripts can be made at all.
fn check_with(
    folder: &Path,
    approved: &BTreeMap<String, String>,
    name: &str,
    with_settings: bool,
    copies: bool,
) -> Load {
    let found = match gather(folder, copies) {
        Ok(found) => found,
        Err(why) => return Load::Broken(why),
    };
    let Found {
        mut files,
        mut left_out,
        hook_files,
        hook_left_out,
        settings,
        settings_refused,
    } = found;
    let settings = settings.filter(|_| with_settings);
    if !with_settings {
        // Notes about settings are for the lead's question, not for this turn.
        left_out.retain(|line| !line.starts_with("settings.json:"));
    }
    // Scripts count only where hooks are passed: they are part of the approval.
    let hooks: Vec<File> = match &settings {
        Some(settings) if settings.has_hooks => {
            left_out.extend(hook_left_out);
            hook_files
                .into_iter()
                .filter(|f| settings.used.contains(&f.rel))
                .collect()
        }
        _ => Vec::new(),
    };
    if with_settings && let Some(why) = settings_refused {
        left_out.push(format!("settings.json: {why}"));
    }
    if files.is_empty() && settings.is_none() {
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
    let mut approvals: BTreeMap<String, String> = files
        .iter()
        .chain(&hooks)
        .map(|f| (f.rel.clone(), f.hash.clone()))
        .collect();
    if let Some(found) = &settings {
        approvals.insert(SETTINGS.to_owned(), found.hash.clone());
        // Whether scripts run from checked copies is part of what was
        // approved: if that changes, the user is asked again.
        // v0.11.9 approved a settings file whose permissions were not passed:
        // the same file now asks again with this record.
        if found.has_permissions {
            approvals.insert(RULES_KEY.to_owned(), "v1".to_owned());
        }
        if !found.used.is_empty() {
            let state = if found.copies { "on" } else { "off" };
            approvals.insert(COPIES_KEY.to_owned(), state.to_owned());
        }
    }
    let mut approved = approved.clone();
    if !with_settings {
        // What only a lead's approval covers: the settings and their scripts.
        approved.remove(SETTINGS);
        approved.retain(|path, _| !path.starts_with("hooks/"));
    }
    if approvals == approved {
        return Load::Ready(Bundle {
            name: name.to_owned(),
            files: files.into_iter().map(|f| (f.rel, f.bytes)).collect(),
            settings: settings.map(|s| s.json),
            hooks: hooks.into_iter().map(|f| (f.rel, f.bytes)).collect(),
        });
    }
    let mut all = Sha256::new();
    for (rel, hash) in &approvals {
        all.update(format!("{rel}\0{hash}\n"));
    }
    Load::Unapproved(Ask {
        hash: hex(&all.finalize()),
        approvals,
        commands: settings
            .as_ref()
            .is_some_and(|s| s.has_hooks || s.has_permissions),
        lines: {
            files.extend(hooks);
            describe(&files, settings.as_ref(), &left_out)
        },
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
        match check_for(&repo.path, &repo.claude_approved, &name, !chief) {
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

/// Everything read from a repo's `.claude` folder.
struct Found {
    files: Vec<File>,
    left_out: Vec<String>,
    /// Scripts of `.claude/hooks`; they count only when hooks are passed.
    hook_files: Vec<File>,
    hook_left_out: Vec<String>,
    settings: Option<Settings>,
    /// Why `.claude/settings.json` is not passed at all, if it is not.
    settings_refused: Option<String>,
}

/// The files that may be passed, and what was left out and why.
fn gather(folder: &Path, copies: bool) -> Result<Found, String> {
    let root = folder.canonicalize().map_err(|e| e.to_string())?;
    let mut found = Found {
        files: Vec::new(),
        left_out: Vec::new(),
        hook_files: Vec::new(),
        hook_left_out: Vec::new(),
        settings: None,
        settings_refused: None,
    };
    let claude = root.join(".claude");
    if !is_plain_dir(&claude) {
        return Ok(found);
    }
    for (kind, dir) in Kind::ALL {
        let top = claude.join(dir);
        if !is_plain_dir(&top) {
            continue;
        }
        if kind == Kind::Hook {
            let (files, left_out) = (&mut found.hook_files, &mut found.hook_left_out);
            walk(&root, &top, dir, kind, 0, files, left_out)?;
        } else {
            let (files, left_out) = (&mut found.files, &mut found.left_out);
            walk(&root, &top, dir, kind, 0, files, left_out)?;
        }
    }
    let scripts: std::collections::BTreeSet<String> =
        found.hook_files.iter().map(|f| f.rel.clone()).collect();
    let file = claude.join(SETTINGS);
    if std::fs::symlink_metadata(&file).is_ok() {
        let parsed = match std::fs::symlink_metadata(&file) {
            Ok(meta) if meta.is_file() && !is_link(&meta) => {
                read_bytes(&root, &file).and_then(|bytes| {
                    parse_settings(&bytes, &mut found.left_out, &scripts, copies, &root)
                })
            }
            _ => Err("it is not a plain file".to_owned()),
        };
        match parsed {
            Ok(settings) => found.settings = settings,
            Err(why) => found.settings_refused = Some(why),
        }
    }
    if found.files.len() > MAX_FILES {
        return Err(format!("it has more than {MAX_FILES} files"));
    }
    let all = found.files.iter().chain(&found.hook_files);
    if all.map(|f| f.bytes.len()).sum::<usize>() > MAX_TOTAL {
        return Err(format!("its files are larger than {} KB", MAX_TOTAL / 1024));
    }
    found.files.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(found)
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
            if !matches!(kind, Kind::Skill | Kind::Hook) {
                left_out.push(format!("{shown}: only skills may be folders"));
            } else if depth + 1 >= MAX_DEPTH {
                left_out.push(format!("{shown}: it is nested too deep"));
            } else {
                walk(root, &path, &shown, kind, depth + 1, files, left_out)?;
            }
        } else if meta.is_file() {
            // A skill is a folder; commands and agents are single files.
            let at_top = depth == 0;
            let misplaced = match kind {
                Kind::Skill => at_top,
                Kind::Command | Kind::Agent => !at_top,
                Kind::Hook => false,
            };
            if misplaced {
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
    // Only text the box can show in full. Hook scripts are text too, of any
    // name: they are shown only for approved hook commands.
    if !markdown && kind != Kind::Hook {
        left_out.push(format!("{shown}: only `.md` files are used"));
        return None;
    }
    let bytes = match read_bytes(root, path) {
        Ok(bytes) => bytes,
        Err(why) => {
            left_out.push(format!("{shown}: {why}"));
            return None;
        }
    };
    let why = if kind == Kind::Hook {
        plain_text(&bytes).err()
    } else {
        refuse(&bytes)
    };
    if let Some(why) = why {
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

/// The bytes of a file inside the repo, read once, at most `MAX_FILE`.
fn read_bytes(root: &Path, path: &Path) -> Result<Vec<u8>, String> {
    // Inside the repo, whatever the system says about the path.
    let real = path.canonicalize().map_err(|e| e.to_string())?;
    if !real.starts_with(root) {
        return Err("it points outside the repo".to_owned());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&real)
        .and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(format!("it is larger than {} KB", MAX_FILE / 1024));
    }
    Ok(bytes)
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

/// The text of a file that is plain: UTF-8 (one byte order mark is dropped),
/// no hidden character, no lone carriage return.
fn plain_text(bytes: &[u8]) -> Result<&str, String> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Err("it is not valid UTF-8".to_owned());
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if let Some(c) = first_hidden(text) {
        return Err(format!(
            "it has a character that shows nothing or is not plain text (U+{:04X})",
            c as u32
        ));
    }
    let lone = text
        .char_indices()
        .any(|(i, c)| c == '\r' && text.as_bytes().get(i + 1) != Some(&b'\n'));
    if lone {
        return Err("it has a lone carriage return".to_owned());
    }
    Ok(text)
}

/// The first character that is not plain text. U+200C (zero width
/// non-joiner) is allowed between two Arabic-script letters, where it is
/// part of how words are written.
fn first_hidden(text: &str) -> Option<char> {
    let chars: Vec<char> = text.chars().collect();
    chars.iter().enumerate().find_map(|(i, &c)| {
        let joins = c == '\u{200C}'
            && i > 0
            && chars.get(i + 1).is_some_and(|&next| arabic_letter(next))
            && arabic_letter(chars[i - 1]);
        (hidden(c) && !joins).then_some(c)
    })
}

/// A letter of the Arabic script blocks.
fn arabic_letter(c: char) -> bool {
    matches!(c as u32,
        0x0600..=0x06FF | 0x0750..=0x077F | 0x0870..=0x089F | 0x08A0..=0x08FF
        | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF)
        && c.is_alphabetic()
}

/// Why a markdown file may not be passed, if it may not. It has to be plain
/// text the box can show in full: UTF-8, no hidden character, no lone
/// carriage return. A header (first line `---`, at the very start, after at
/// most one byte order mark) has to be real YAML whose keys, at any depth,
/// are all in `ALLOWED_KEYS`; one that does not parse is refused.
fn refuse(bytes: &[u8]) -> Option<String> {
    let text = match plain_text(bytes) {
        Ok(text) => text,
        Err(why) => return Some(why),
    };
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
        // Only `---` and an optional carriage return end the header.
        if line.strip_suffix('\r').unwrap_or(line) == "---" {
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
fn describe(files: &[File], settings: Option<&Settings>, left_out: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(settings) = settings {
        wrap(
            &mut lines,
            &format!(
                "settings: .claude/{SETTINGS} ({} bytes): shell commands that run on this \
                 computer, env variables and permission rules, in every turn of this repo",
                settings.size
            ),
        );
        for line in &settings.lines {
            wrap(&mut lines, line);
        }
    }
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

/// The hooks and env of `.claude/settings.json`, as they are passed.
struct Settings {
    hash: String,
    size: usize,
    /// The generated file: only `hooks`, `env` and `permissions`, only what was checked.
    json: Vec<u8>,
    /// What the box shows: every hook, variable and rule, in full.
    lines: Vec<String>,
    has_hooks: bool,
    has_permissions: bool,
    /// The hook scripts that a hook command really runs as checked copies.
    used: std::collections::BTreeSet<String>,
    /// Whether checked copies of scripts were possible when this was read.
    copies: bool,
}

/// The hook events that are passed. Any other is refused: an event that
/// fires somewhere new must be understood before it is passed.
const EVENTS: [&str; 9] = [
    "PreToolUse",
    "PostToolUse",
    "UserPromptSubmit",
    "Stop",
    "SubagentStop",
    "Notification",
    "SessionStart",
    "SessionEnd",
    "PreCompact",
];

/// Said above the hooks in the box.
const HOOKS_WARNING: &str = "WARNING: hooks are shell commands. They run on this computer, as you, \
    on every matching step of an agent turn, and can read and change your files and this app's \
    files. Only the scripts of `.claude/hooks` shown below as checked are checked.";

/// Said above the hooks in the box, once.
const HOOKS_TRUST: &str = "Approving hooks means trusting this repo's code: commands like \
    npm test or make run repo files that are not checked.";

/// What stands in the box for the private folder, which is new every turn.
const PRIVATE: &str = "<private folder>";

/// Said above the env in the box.
const ENV_WARNING: &str = "WARNING: env values can make tools load code or send data elsewhere. \
    Approve only names you know.";

/// The part of a hook command that points at a repo file that is not
/// checked, if one does.
fn unchecked_repo_path(command: &str) -> Option<String> {
    let at = [".claude", "CLAUDE_PROJECT_DIR", "./", "../", ".\\"]
        .iter()
        .filter_map(|needle| command.find(needle))
        .min()?;
    // After the last space or quote before it (whatever its width).
    let from = command[..at]
        .char_indices()
        .rfind(|&(_, c)| c.is_whitespace() || c == '"' || c == '\'')
        .map_or(0, |(i, c)| i + c.len_utf8());
    let word: String = command[from..]
        .chars()
        .take_while(|c| !c.is_whitespace())
        .take(80)
        .collect();
    Some(word)
}

/// Words that may start a hook command that runs a checked script.
const INTERPRETERS: [&str; 6] = ["bash", "sh", "python", "python3", "node", "pwsh"];

/// A folder name that goes into a shell command as it is: no space, quote,
/// `$`, backslash or anything else a shell would read.
fn shell_plain(path: &str) -> bool {
    // `~` is plain inside a Windows short name (`RUNNER~1`), but a shell
    // expands it at the start of a word or after `:`.
    let mut before = None;
    !path.is_empty()
        && path.chars().all(|c| {
            let ok = c.is_ascii_alphanumeric()
                || matches!(c, '/' | ':' | '.' | '_' | '-')
                || (c == '~' && before.is_some_and(|b| b != ':'));
            before = Some(c);
            ok
        })
}

/// A hook command that is exactly one plain shape: an optional interpreter
/// word, one script of the repo's `.claude/hooks` named through
/// `$CLAUDE_PROJECT_DIR` (also `${...}`, also inside double quotes), and
/// arguments of plain characters. Nothing else is read as such a command.
/// Returns the command pointed at `dir`, without any quote added, and the
/// script (`hooks/name`). `dir` must be `shell_plain`.
fn point_at_copy(command: &str, dir: &str) -> Option<(String, String)> {
    if !shell_plain(dir) || command.contains("  ") {
        return None;
    }
    let (word, rest) = command.split_once(' ').unwrap_or((command, ""));
    let (interpreter, path, args) = if INTERPRETERS.contains(&word) {
        let (path, args) = rest.split_once(' ').unwrap_or((rest, ""));
        (Some(word), path, args)
    } else {
        (None, word, rest)
    };
    let inner = match path.strip_prefix('"') {
        Some(quoted) => quoted.strip_suffix('"')?,
        None => path,
    };
    let name = ["$CLAUDE_PROJECT_DIR", "${CLAUDE_PROJECT_DIR}"]
        .iter()
        .find_map(|var| inner.strip_prefix(&format!("{var}/.claude/hooks/")))?;
    let name_plain = !name.is_empty()
        && name.split('/').all(name_ok)
        && !name.contains("//")
        && !name.ends_with('/');
    let args_plain = args
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | ':' | '=' | '-' | ' '));
    if !name_plain || !args_plain {
        return None;
    }
    let mut out = String::new();
    if let Some(word) = interpreter {
        out.push_str(word);
        out.push(' ');
    }
    out.push_str(&format!("{dir}/{name}"));
    if !args.is_empty() {
        out.push(' ');
        out.push_str(args);
    }
    Some((out, format!("hooks/{name}")))
}

/// Where the checked copies of hook scripts go in the private folder, as
/// the shell sees it, if that is a path that needs no quoting.
fn private_hooks_dir(folder: &Path, name: &str) -> Option<String> {
    let dir = format!(
        "{}/{name}-hooks",
        folder.to_string_lossy().replace('\\', "/")
    );
    shell_plain(&dir).then_some(dir)
}

/// Whether hook scripts can be run from a copy at all: the private folder's
/// own path has to be plain. (Without a private folder nothing is written.)
fn copies_possible() -> bool {
    match FOLDER.get() {
        Some(folder) => private_hooks_dir(folder, "x").is_some(),
        None => cfg!(test),
    }
}

/// The copy of the settings with every hook command of the plain shape
/// pointed at the private scripts in `dir`. Others are left as they are.
fn rewritten(
    json: &[u8],
    dir: &str,
    copied: &std::collections::BTreeSet<String>,
) -> std::io::Result<Vec<u8>> {
    let mut value: serde_json::Value = serde_json::from_slice(json)?;
    if let Some(events) = value.get_mut("hooks").and_then(|h| h.as_object_mut()) {
        for entries in events.values_mut().filter_map(|e| e.as_array_mut()) {
            for entry in entries {
                let hooks = entry.get_mut("hooks").and_then(|h| h.as_array_mut());
                for hook in hooks.into_iter().flatten() {
                    let command = hook.get("command").and_then(|c| c.as_str());
                    // Only a script that was copied: never a path that is not there.
                    let copy = command.and_then(|c| point_at_copy(c, dir));
                    if let Some((command, _)) = copy.filter(|(_, script)| copied.contains(script)) {
                        hook["command"] = command.into();
                    }
                }
            }
        }
    }
    Ok(value.to_string().into_bytes())
}

/// Env names that are refused, whatever the value: they point a program at
/// other credentials, other servers or other code, or hold a secret. This
/// is a list of what is known to be dangerous, not of what is safe: a name
/// that is not on it is shown in the box and decided by the user.
fn env_name_refused(name: &str) -> Option<&'static str> {
    let up = name.to_ascii_uppercase();
    const PREFIXES: &[&str] = &[
        "ANTHROPIC_",
        "CLAUDE",
        "SUGENTO",
        "OPENAI_",
        "GEMINI_",
        "GOOGLE_",
        "AWS_",
        "AZURE_",
        "GIT_",
        "SSH_",
        "LD_",
        "DYLD_",
        "NODE_",
        "NPM_",
        "PYTHON",
        "XDG_",
        "CARGO_",
        "RUST",
        "JAVA",
        "_JAVA",
        "GH_",
        "DOTNET_",
        "COR_",
        "CORECLR_",
        "PIP_",
        "PERL",
        "OPENSSL",
        "SSL_",
        "YARN_",
        "BUN_",
        "DENO_",
        "UV_",
        "MSYS",
        "BUNDLE_",
        "GEM_",
        "DOCKER_",
        "KUBE",
        "MAKE",
        "GCONV",
        "PHP",
        "LUA_",
        "R_",
        "GO",
        "NIX_",
        "CONDA_",
        "VIRTUAL_ENV",
        "PNPM_",
        "COMPOSER_",
        "MAVEN_",
        "GRADLE_",
        "NUGET_",
        "MSBUILD",
        "JDK_JAVA",
        "POWERSHELL",
        "LESS",
        "TERMINFO",
        "ELECTRON_",
        "MOZ",
    ];
    const NAMES: &[&str] = &[
        "PATH",
        "PATHEXT",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
        "SHELL",
        "COMSPEC",
        "SYSTEMROOT",
        "WINDIR",
        "HOMEDRIVE",
        "HOMEPATH",
        "ENV",
        "BASH_ENV",
        "IFS",
        "PROMPT_COMMAND",
        "EDITOR",
        "VISUAL",
        "PAGER",
        "CLASSPATH",
        "PERL5LIB",
        "RUBYLIB",
        "RUBYOPT",
        "GOFLAGS",
        "GOPATH",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "CURL_CA_BUNDLE",
        "REQUESTS_CA_BUNDLE",
        "NO_PROXY",
        "PSMODULEPATH",
        "ZDOTDIR",
        "BROWSER",
        "CC",
        "CXX",
        "CPP",
        "LDFLAGS",
        "CFLAGS",
        "CXXFLAGS",
        "MFLAGS",
        "MANPATH",
        "INFOPATH",
        "LOCPATH",
        "NLSPATH",
        "HOSTALIASES",
        "GREP_OPTIONS",
        "SHELLOPTS",
        "BASHOPTS",
        "TERM",
        "LANG",
        "LC_ALL",
        "TZ",
    ];
    const SUFFIXES: [&str; 10] = [
        "_API_KEY",
        "_TOKEN",
        "_KEY",
        "_SECRET",
        "_PASSWORD",
        "_PASSWD",
        "_CREDENTIALS",
        "_PROXY",
        "_PRIVATE_KEY",
        "_AUTH",
    ];
    if PREFIXES.iter().any(|p| up.starts_with(p)) {
        return Some("it can redirect credentials or change where programs load from");
    }
    if NAMES.contains(&up.as_str()) || SUFFIXES.iter().any(|s| up.ends_with(s)) {
        return Some(
            "it can redirect credentials, hold a secret or change where programs load from",
        );
    }
    if up.contains("PROXY") || up.contains("TOKEN") || up.contains("SECRET") {
        return Some("it can redirect traffic or hold a secret");
    }
    None
}

/// A string from the settings that may be shown and passed on.
fn setting_text<'a>(value: &'a serde_json::Value, what: &str) -> Result<&'a str, String> {
    let text = value
        .as_str()
        .ok_or_else(|| format!("{what} is not a string"))?;
    if text.is_empty() || text.contains('\r') || text.contains('\0') {
        return Err(format!("{what} is empty or has a carriage return"));
    }
    if let Some(c) = first_hidden(text) {
        return Err(format!(
            "{what} has a hidden character (U+{:04X})",
            c as u32
        ));
    }
    Ok(text)
}

fn only_keys(
    map: &serde_json::Map<String, serde_json::Value>,
    allowed: &[&str],
    what: &str,
) -> Result<(), String> {
    match map.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(key) => Err(format!("{what} has the key `{key}`, which is not passed")),
        None => Ok(()),
    }
}

/// The hooks and env of a settings file. `Ok(None)`: it has neither. `Err`:
/// the whole file is not passed, and nothing of it is. Other top-level keys
/// are only listed in `ignored`.
fn parse_settings(
    bytes: &[u8],
    ignored: &mut Vec<String>,
    scripts: &std::collections::BTreeSet<String>,
    copies: bool,
    repo: &Path,
) -> Result<Option<Settings>, String> {
    use serde_json::{Map, Value, json};
    let text = plain_text(bytes)?;
    let Value::Object(top) =
        serde_json::from_str::<Value>(text).map_err(|e| format!("it is not valid JSON: {e}"))?
    else {
        return Err("it is not a JSON object".to_owned());
    };
    let mut used = std::collections::BTreeSet::new();
    let mut hook_lines = Vec::new();
    let mut env_lines = Vec::new();
    let mut permission_lines = Vec::new();
    let mut notes = Vec::new();
    let mut out = Map::new();
    for (key, value) in &top {
        match key.as_str() {
            "hooks" => {
                let Value::Object(events) = value else {
                    return Err("`hooks` is not an object".to_owned());
                };
                let mut clean = Map::new();
                for (event, list) in events {
                    if !EVENTS.contains(&event.as_str()) {
                        return Err(format!(
                            "the hook event `{}` is not passed (only {})",
                            event.escape_debug(),
                            EVENTS.join(", ")
                        ));
                    }
                    let Value::Array(entries) = list else {
                        return Err(format!("hook `{event}` is not a list"));
                    };
                    let mut kept = Vec::new();
                    for entry in entries {
                        let Value::Object(entry) = entry else {
                            return Err(format!(
                                "hook `{event}` has an entry that is not an object"
                            ));
                        };
                        only_keys(entry, &["matcher", "hooks"], &format!("a `{event}` hook"))?;
                        let mut matcher = None;
                        if let Some(m) = entry.get("matcher") {
                            matcher = Some(setting_text(m, "a hook matcher")?.to_owned());
                        }
                        let Some(Value::Array(commands)) = entry.get("hooks") else {
                            return Err(format!("a `{event}` hook has no `hooks` list"));
                        };
                        let mut inner = Vec::new();
                        for hook in commands {
                            let Value::Object(hook) = hook else {
                                return Err(format!("a `{event}` hook is not an object"));
                            };
                            only_keys(
                                hook,
                                &["type", "command", "timeout"],
                                &format!("a `{event}` hook"),
                            )?;
                            if hook.get("type").and_then(Value::as_str) != Some("command") {
                                return Err(format!(
                                    "a `{event}` hook is not of type `command`: only commands are passed"
                                ));
                            }
                            let command = setting_text(
                                hook.get("command").unwrap_or(&Value::Null),
                                "a hook command",
                            )?;
                            let mut item = json!({"type": "command", "command": command});
                            let mut shown = format!("hook {event}");
                            if let Some(m) = &matcher {
                                shown.push_str(&format!(" matcher `{m}`"));
                            }
                            if let Some(timeout) = hook.get("timeout") {
                                let Some(t) = timeout.as_u64().filter(|t| (1..=3600).contains(t))
                                else {
                                    return Err(
                                        "a hook timeout is not 1 to 3600 seconds".to_owned()
                                    );
                                };
                                item["timeout"] = json!(t);
                                shown.push_str(&format!(" timeout {t}s"));
                            }
                            // The command as it runs: a plain one is pointed at
                            // the checked copy, any other is left as it is.
                            // Only for a script that was read and passed.
                            let shaped = point_at_copy(command, "/private")
                                .filter(|(_, script)| scripts.contains(script));
                            let copy = shaped.clone().filter(|_| copies);
                            let runs = match &copy {
                                Some((text, _)) => text.replacen("/private", PRIVATE, 1),
                                None => command.to_owned(),
                            };
                            hook_lines.push(format!("{shown}, runs:"));
                            for line in runs.split('\n') {
                                hook_lines.push(format!("    {line}"));
                            }
                            if let Some((_, script)) = copy {
                                hook_lines.push(format!(
                                    "  runs the checked copy of {script} (shown below)"
                                ));
                                used.insert(script);
                            } else if let Some((_, script)) = shaped {
                                // Hashed and shown, so a change asks again,
                                // but it runs where the turn runs.
                                hook_lines.push(format!(
                                    "  WARNING: checked copies are off here (the path of Sugento's private data folder has a space or another character a shell would read). {script} is checked now, but the command runs the file in the turn's working folder, which can change without a question."
                                ));
                                used.insert(script);
                            } else if let Some(word) = unchecked_repo_path(command) {
                                hook_lines.push(format!(
                                    "  WARNING: runs a file from the repo that is not checked: {word}"
                                ));
                            }
                            inner.push(item);
                        }
                        let mut entry = json!({"hooks": inner});
                        if let Some(m) = matcher {
                            entry["matcher"] = json!(m);
                        }
                        kept.push(entry);
                    }
                    if !kept.is_empty() {
                        clean.insert(event.clone(), Value::Array(kept));
                    }
                }
                if !clean.is_empty() {
                    hook_lines.insert(0, HOOKS_TRUST.to_owned());
                    hook_lines.insert(0, HOOKS_WARNING.to_owned());
                    out.insert("hooks".to_owned(), Value::Object(clean));
                }
            }
            "env" => {
                let Value::Object(vars) = value else {
                    return Err("`env` is not an object".to_owned());
                };
                let mut clean = Map::new();
                for (name, value) in vars {
                    let valid = !name.is_empty()
                        && name.len() <= 64
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        && !name.starts_with(|c: char| c.is_ascii_digit());
                    if !valid {
                        return Err(format!(
                            "the env name `{}` is not allowed",
                            name.escape_debug()
                        ));
                    }
                    if let Some(why) = env_name_refused(name) {
                        return Err(format!("the env name `{name}` is refused: {why}"));
                    }
                    let text = setting_text(value, &format!("the value of `{name}`"))?;
                    if text.len() > 4096 || text.chars().any(char::is_control) {
                        return Err(format!(
                            "the value of `{name}` is too long or has a control character"
                        ));
                    }
                    if clean.is_empty() {
                        env_lines.push(ENV_WARNING.to_owned());
                    }
                    env_lines.push(format!("env {name}={text}"));
                    clean.insert(name.clone(), json!(text));
                }
                if !clean.is_empty() {
                    out.insert("env".to_owned(), Value::Object(clean));
                }
            }
            "permissions" => {
                if let Some((clean, lines)) = parse_permissions(value, repo)? {
                    permission_lines = lines;
                    out.insert("permissions".to_owned(), clean);
                }
            }
            other => notes.push(format!(
                "{SETTINGS}: the key `{}` is not passed",
                other.escape_debug()
            )),
        }
    }
    if out.is_empty() {
        return Ok(None);
    }
    ignored.extend(notes);
    let has_hooks = out.contains_key("hooks");
    let has_permissions = out.contains_key("permissions");
    hook_lines.extend(env_lines);
    hook_lines.extend(permission_lines);
    Ok(Some(Settings {
        hash: hex(&Sha256::digest(bytes)),
        size: bytes.len(),
        json: Value::Object(out).to_string().into_bytes(),
        lines: hook_lines,
        has_hooks,
        has_permissions,
        used,
        copies,
    }))
}

/// Said above the permission rules in the box.
const PERMISSIONS_NOTE: &str = "Permission rules: deny and ask rules only make agents stop or \
    ask more. Allow rules, a default mode and extra folders give more power than Sugento's own \
    rules do. Bypassing permissions is refused.";

/// Said above the allow rules in the box.
const ALLOW_WARNING: &str = "WARNING: allow rules let agents use these tools in this repo without \
    being stopped, beyond what Sugento allows by itself. Approve only rules you understand.";

/// A rule that names a whole tool or starts with a wildcard: it covers far
/// more than one command or file.
fn broad_rule(rule: &str) -> bool {
    match rule.split_once('(') {
        None => true,
        Some((_, inner)) => {
            let inner = inner.trim_end_matches(')').trim();
            inner.is_empty()
                || inner.starts_with('*')
                || inner.starts_with(':')
                || inner.contains("**")
        }
    }
}

/// The absolute path of `dir` (from the settings) if it is inside `repo`: no `..`, no `~`, no
/// variable, and after links are resolved still under the repo folder. The
/// CLI is given this path, never the raw text: a relative one would be
/// read from another folder.
fn inside_repo(dir: &str, repo: &Path) -> Option<String> {
    use std::path::Component;
    if dir.starts_with('~') || dir.contains('$') || dir.contains('%') {
        return None;
    }
    let path = Path::new(dir);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        repo.join(path)
    };
    // Only a real folder, after links are resolved: a missing one could
    // later be a link that points outside the repo.
    let checked = full.canonicalize().ok().filter(|p| p.is_dir())?;
    let (real, root) = (comparable(&checked), comparable(repo));
    let inside = real == root || real.starts_with(&format!("{root}/"));
    inside.then(|| shown_path(&checked))
}

/// Said above the extra folders in the box.
const FOLDERS_NOTE: &str = "Extra folders are folders of your main copy of the repo, not of the \
    agent's working copy.";

/// A repo on a network share: its paths cannot be passed on safely.
fn is_unc(repo: &Path) -> bool {
    let text = repo.to_string_lossy();
    text.starts_with(r"\\?\UNC\") || (text.starts_with(r"\\") && !text.starts_with(r"\\?\"))
}

/// Whether `pattern` (with `*` for any text) matches `text`. Linear in
/// practice: one point to go back to, and runs of `*` count once.
fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    // Where the last `*` was, and how much text it has taken so far.
    let mut back: Option<(usize, usize)> = None;
    while ti < t.len() {
        if p.get(pi) == Some(&'*') {
            while p.get(pi) == Some(&'*') {
                pi += 1;
            }
            back = Some((pi, ti));
        } else if p.get(pi) == Some(&t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some((star, taken)) = back {
            back = Some((star, taken + 1));
            (pi, ti) = (star, taken + 1);
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Whether a tool name (lower case) of a deny or ask rule could match
/// Sugento's own tools: by name, by a prefix, or by a wildcard.
fn hits_sugento_tools(tool: &str) -> bool {
    let ours = format!("mcp__{}", crate::mcp::NAME);
    tool.starts_with(&ours) || glob(tool, &ours) || glob(tool, &format!("{ours}__report"))
}

/// A path as given to the CLI: without the `\\?\` start Windows adds.
fn shown_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

/// A path as plain text for comparing: no `\\?\` start, `/` between parts,
/// no closing `/`, and no case on Windows.
fn comparable(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text);
    let text = text.trim_end_matches('/');
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text.to_owned()
    }
}

/// The `permissions` of a settings file: what is passed and what the box
/// shows. `Err` refuses the whole file.
fn parse_permissions(
    value: &serde_json::Value,
    repo: &Path,
) -> Result<Option<(serde_json::Value, Vec<String>)>, String> {
    use serde_json::{Map, Value, json};
    let Value::Object(map) = value else {
        return Err("`permissions` is not an object".to_owned());
    };
    only_keys(
        map,
        &[
            "allow",
            "deny",
            "ask",
            "defaultMode",
            "additionalDirectories",
        ],
        "`permissions`",
    )?;
    let mut clean = Map::new();
    let mut lines = Vec::new();
    for kind in ["deny", "ask", "allow", "additionalDirectories"] {
        let Some(list) = map.get(kind) else { continue };
        let Value::Array(items) = list else {
            return Err(format!("`permissions.{kind}` is not a list"));
        };
        if items.len() > 200 {
            return Err(format!("`permissions.{kind}` has more than 200 entries"));
        }
        let mut kept = Vec::new();
        for item in items {
            let text = setting_text(item, &format!("a `permissions.{kind}` entry"))?;
            if text.len() > 512 || text.chars().any(char::is_control) {
                return Err(format!(
                    "a `permissions.{kind}` entry is too long or has a control character"
                ));
            }
            if text != text.trim() {
                return Err(format!(
                    "a `permissions.{kind}` entry has a space at its start or end"
                ));
            }
            let mut text = text.to_owned();
            if kind == "additionalDirectories" {
                if is_unc(repo) {
                    return Err(
                        "extra folders are not passed for a repo on a network share (UNC path)"
                            .to_owned(),
                    );
                }
                // The checked absolute path is what is shown and passed.
                text = inside_repo(&text, repo).ok_or_else(|| {
                    format!("the extra folder `{text}` is not a real folder inside the repo folder: refused")
                })?;
                if text.chars().any(char::is_control) || first_hidden(&text).is_some() {
                    return Err("an extra folder path has a hidden character: refused".to_owned());
                }
                if !lines.iter().any(|l| l == FOLDERS_NOTE) {
                    lines.push(FOLDERS_NOTE.to_owned());
                }
            }
            let tool = text.split('(').next().unwrap_or("").to_ascii_lowercase();
            if kind != "allow" && kind != "additionalDirectories" && hits_sugento_tools(&tool) {
                return Err(format!(
                    "the {kind} rule `{text}` would stop Sugento's own tools: refused"
                ));
            }
            if kind == "allow" && kept.is_empty() {
                lines.push(ALLOW_WARNING.to_owned());
            }
            lines.push(format!("permission {kind}: {text}"));
            let power = ["bash", "powershell", "webfetch", "mcp__"]
                .iter()
                .any(|t| tool.starts_with(t));
            if kind == "allow" && (power || broad_rule(&text)) {
                lines.push(
                    "  WARNING: this allow rule is broad: it can run commands, reach the network or other tools, or covers a whole tool or a wildcard start"
                        .to_owned(),
                );
            }
            kept.push(json!(text));
        }
        if !kept.is_empty() {
            clean.insert(kind.to_owned(), Value::Array(kept));
        }
    }
    if let Some(mode) = map.get("defaultMode") {
        let mode = setting_text(mode, "the default mode")?;
        match mode {
            "default" => {}
            "acceptEdits" | "plan" | "dontAsk" => {
                lines.push(format!("permission defaultMode: {mode}"));
                lines.push(
                    "  WARNING: this is not the default mode. (Sugento sets its own mode for every turn.)"
                        .to_owned(),
                );
            }
            "bypassPermissions" => {
                return Err(
                    "the default mode `bypassPermissions` removes every question: refused"
                        .to_owned(),
                );
            }
            other => {
                return Err(format!(
                    "the default mode `{}` is not known: refused",
                    other.escape_debug()
                ));
            }
        }
        clean.insert("defaultMode".to_owned(), json!(mode));
    }
    if clean.is_empty() {
        return Ok(None);
    }
    lines.insert(0, PERMISSIONS_NOTE.to_owned());
    Ok(Some((Value::Object(clean), lines)))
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

/// One turn's private settings file, removed with this value.
#[derive(Debug)]
pub struct SettingsFile(pub PathBuf);

impl Drop for SettingsFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What was written for one turn.
#[derive(Debug, Default)]
pub struct Written {
    pub plugins: Vec<PluginDir>,
    pub settings: Option<SettingsFile>,
    /// The private copies of the approved hook scripts; the hook commands
    /// run these. Removed with the turn.
    pub hooks: Option<PluginDir>,
    /// Said to the user when something approved could not be passed.
    pub notice: Option<String>,
}

/// Writes every bundle as a folder of its own in the private folder, and the
/// settings as a file of its own next to them (never inside a plugin).
/// Nothing is passed if the folder was not set up, or a write failed; the
/// notice says so, for the user.
pub fn write_all(bundles: &[Bundle]) -> Written {
    write_all_in(FOLDER.get().map(PathBuf::as_path), bundles)
}

fn write_all_in(folder: Option<&Path>, bundles: &[Bundle]) -> Written {
    let mut out = Written::default();
    if bundles.is_empty() {
        return out;
    }
    let Some(folder) = folder else {
        out.notice = Some("Repo Claude files not passed: no private folder.".to_owned());
        return out;
    };
    let mut failed = Vec::new();
    for bundle in bundles {
        if !bundle.files.is_empty() {
            match write(folder, bundle) {
                Ok(dir) => out.plugins.push(dir),
                Err(error) => failed.push(format!(
                    "Repo skills, commands and agents of `{}` not passed: {error}",
                    bundle.name
                )),
            }
        }
        if let Some(json) = &bundle.settings {
            if out.settings.is_some() {
                failed.push("Repo hooks and env of a second repo not passed.".to_owned());
                continue;
            }
            match write_settings(folder, json, &bundle.hooks, &mut out.hooks) {
                Ok(file) => out.settings = Some(file),
                Err(error) => failed.push(format!("Repo hooks and env not passed: {error}")),
            }
        }
    }
    out.notice = failed.into_iter().next();
    out
}

fn random_name() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(hex(&bytes))
}

/// A new owner-only file with a random name: the generated settings. The
/// approved hook scripts go to a private folder of their own first, and the
/// commands are pointed at it.
fn write_settings(
    folder: &Path,
    json: &[u8],
    scripts: &[(String, Vec<u8>)],
    copies: &mut Option<PluginDir>,
) -> std::io::Result<SettingsFile> {
    make_dir(folder)?;
    let name = random_name()?;
    let mut json = json.to_vec();
    // A private path that needs quoting is not used: the commands stay as
    // they are, as the box said.
    if !scripts.is_empty() && private_hooks_dir(folder, &name).is_some() {
        let dir = PluginDir(folder.join(format!("{name}-hooks")));
        make_dir(&dir.0)?;
        for (rel, bytes) in scripts {
            let parts: Vec<&str> = rel.split('/').collect();
            // `hooks/...`: the first part is the folder the commands name.
            if parts.first() != Some(&"hooks") || parts.iter().any(|p| !name_ok(p)) {
                return Err(std::io::Error::new(ErrorKind::InvalidInput, "bad name"));
            }
            let (file, parents) = parts[1..].split_last().expect("a path has a name");
            let parent = parents.iter().fold(dir.0.clone(), |p, part| p.join(part));
            put(&parent, file, bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // Owner only, and a script can be run by name.
                std::fs::set_permissions(
                    parent.join(file),
                    std::fs::Permissions::from_mode(0o700),
                )?;
            }
        }
        let copied = scripts.iter().map(|(rel, _)| rel.clone()).collect();
        json = rewritten(
            &json,
            &private_hooks_dir(folder, &name).unwrap_or_default(),
            &copied,
        )?;
        *copies = Some(dir);
    }
    let file = SettingsFile(folder.join(format!("{name}.settings.json")));
    put(folder, &file_name(&file.0), &json)?;
    Ok(file)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A new folder with a random name: a manifest of ours and the bundle's
/// files, each a new owner-only file. No hooks, servers or settings.
pub fn write(folder: &Path, bundle: &Bundle) -> std::io::Result<PluginDir> {
    let dir = PluginDir(folder.join(random_name()?));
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
            seed_folders: Vec::new(),
            seed_off: false,
            seed_from_workers: false,
            managed_seed: false,
            max_workers: 0,
            github: None,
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
            settings: Some(b"{}".to_vec()),
            hooks: Vec::new(),
        };
        // No private folder: nothing is written, and it is said.
        let none = write_all_in(None, std::slice::from_ref(&bundle));
        assert!(none.plugins.is_empty() && none.settings.is_none());
        assert!(none.notice.is_some_and(|w| w.contains("not passed")));
        // A folder that cannot be made (below a file): same.
        let blocker =
            std::env::temp_dir().join(format!("sugento-claude-blocked-{}", std::process::id()));
        std::fs::write(&blocker, "x").unwrap();
        let blocked = write_all_in(Some(&blocker.join("below")), &[bundle]);
        assert!(blocked.plugins.is_empty() && blocked.settings.is_none());
        assert!(blocked.notice.is_some_and(|w| w.contains("not passed")));
        let _ = std::fs::remove_file(blocker);
        assert!(write_all_in(None, &[]).notice.is_none());
    }

    #[test]
    fn a_path_that_climbs_is_not_written() {
        let out = std::env::temp_dir().join(format!("sugento-claude-climb-{}", std::process::id()));
        make_dir(&out).unwrap();
        for rel in ["../x.md", "skills/../x.md", "/x.md", "skills//x.md"] {
            let bundle = Bundle {
                name: "sugplug".to_owned(),
                files: vec![(rel.to_owned(), b"x".to_vec())],
                settings: None,
                hooks: Vec::new(),
            };
            assert!(write(&out, &bundle).is_err(), "{rel}");
        }
        let _ = std::fs::remove_dir_all(out);
    }

    const SETTINGS_TEXT: &str = r#"{
        "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [
            {"type": "command", "command": "echo one\necho two", "timeout": 5}]}]},
        "env": {"MY_MODE": "fast"},
        "model": "opus"
    }"#;

    fn with_settings(label: &str, text: &str) -> PathBuf {
        let dir = repo(label);
        std::fs::write(dir.join(".claude/settings.json"), text).unwrap();
        dir
    }

    #[test]
    fn hooks_and_env_are_shown_in_full_and_only_they_are_passed() {
        let dir = with_settings("settings-ask", SETTINGS_TEXT);
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        // Long lines are cut in the box: the two parts are joined again.
        let shown = ask.lines.concat();
        for wanted in [
            "hook PreToolUse matcher `Bash` timeout 5s, runs:",
            "    echo one",
            "    echo two",
            "env MY_MODE=fast",
            "not passed, settings.json: the key `model` is not passed",
        ] {
            assert!(shown.contains(wanted), "{wanted} not in {shown}");
        }
        assert!(ask.approvals.contains_key("settings.json"));
        let Load::Ready(bundle) = check(&dir, &ask.approvals, "sugplug") else {
            panic!("expected the files");
        };
        let json: serde_json::Value =
            serde_json::from_slice(bundle.settings.as_ref().unwrap()).unwrap();
        let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["env", "hooks"]);
        assert_eq!(json["env"]["MY_MODE"], "fast");
        assert_eq!(json["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"], 5);
        // A changed settings file asks again; so does one added later.
        let approved = ask.approvals;
        std::fs::write(
            dir.join(".claude/settings.json"),
            SETTINGS_TEXT.replace("fast", "slow"),
        )
        .unwrap();
        assert!(matches!(
            check(&dir, &approved, "sugplug"),
            Load::Unapproved(_)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_alone_are_asked_about_and_the_orchestrator_never_gets_them() {
        let dir = with_settings("settings-only", SETTINGS_TEXT);
        let _ = std::fs::remove_dir_all(dir.join(".claude/skills"));
        let _ = std::fs::remove_dir_all(dir.join(".claude/commands"));
        let _ = std::fs::remove_dir_all(dir.join(".claude/agents"));
        let approved = approve(&dir);
        assert_eq!(approved.keys().collect::<Vec<_>>(), ["settings.json"]);
        let repos = [repo_struct(&dir, approved)];
        let worker = Role::Worker { repo: 0, card: 1 };
        let turn = for_turn(Some(&worker), &repos);
        assert!(turn.bundles[0].settings.is_some() && turn.bundles[0].files.is_empty());
        // The orchestrator: nothing from settings, and no question.
        let turn = for_turn(Some(&Role::Chief), &repos);
        assert!(turn.bundles.is_empty() && turn.asks.is_empty());
        // A reviewer: nothing.
        let turn = for_turn(None, &repos);
        assert!(turn.bundles.is_empty() && turn.asks.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_orchestrator_still_gets_the_files_when_settings_were_approved() {
        let dir = with_settings("settings-chief", SETTINGS_TEXT);
        let repos = [repo_struct(&dir, approve(&dir))];
        let turn = for_turn(Some(&Role::Chief), &repos);
        assert_eq!(turn.bundles.len(), 1);
        assert!(turn.bundles[0].settings.is_none());
        assert_eq!(turn.bundles[0].files.len(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dangerous_env_names_and_odd_settings_are_refused_as_a_whole() {
        let names = [
            "ANTHROPIC_BASE_URL",
            "claude_config_dir",
            "OPENAI_API_KEY",
            "MY_API_KEY",
            "GITHUB_TOKEN",
            "HTTP_PROXY",
            "https_proxy",
            "NODE_OPTIONS",
            "PATH",
            "Path",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "GIT_SSH_COMMAND",
            "SSH_AUTH_SOCK",
            "SUGENTO_TOKEN",
            "PYTHONPATH",
        ];
        for name in names {
            let text = format!(r#"{{"env": {{"{name}": "x"}}}}"#);
            let dir = with_settings(&format!("env-{name}"), &text);
            let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
                panic!("expected a question");
            };
            assert!(!ask.approvals.contains_key("settings.json"), "{name}");
            let shown = ask.lines.concat();
            assert!(
                shown.contains(&format!("the env name `{name}` is refused")),
                "{shown}"
            );
            let _ = std::fs::remove_dir_all(dir);
        }
        let bad = [
            ("notjson", "{".to_owned()),
            ("array", "[]".to_owned()),
            (
                "prompt",
                r#"{"hooks":{"Stop":[{"hooks":[{"type":"prompt","prompt":"x"}]}]}}"#.to_owned(),
            ),
            (
                "extra",
                r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"x","shell":"y"}]}]}}"#
                    .to_owned(),
            ),
            (
                "escape",
                r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"ls \u202e"}]}]}}"#
                    .to_owned(),
            ),
            ("raw", "{\"env\": {\"A\": \"b\u{202e}\"}}".to_owned()),
            ("number", r#"{"env":{"A":1}}"#.to_owned()),
            ("newline", r#"{"env":{"A":"x\ny"}}"#.to_owned()),
            ("event", r#"{"hooks":{"a b":[]}}"#.to_owned()),
            (
                "timeout",
                r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"x","timeout":0}]}]}}"#
                    .to_owned(),
            ),
        ];
        for (label, text) in bad {
            let dir = with_settings(&format!("bad-{label}"), &text);
            let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
                panic!("{label}: expected a question");
            };
            assert!(!ask.approvals.contains_key("settings.json"), "{label}");
            assert!(
                ask.lines.concat().contains("not passed, settings.json"),
                "{label}"
            );
            let _ = std::fs::remove_dir_all(dir);
        }
        // No other files: the refusal is still said.
        let dir = with_settings("refused-alone", r#"{"env":{"PATH":"x"}}"#);
        let _ = std::fs::remove_dir_all(dir.join(".claude/skills"));
        let _ = std::fs::remove_dir_all(dir.join(".claude/commands"));
        let _ = std::fs::remove_dir_all(dir.join(".claude/agents"));
        assert!(matches!(
            check(&dir, &BTreeMap::new(), "sugplug"),
            Load::Broken(_)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_with_nothing_to_pass_ask_nothing() {
        let dir = with_settings("settings-none", r#"{"model":"opus"}"#);
        let _ = std::fs::remove_dir_all(dir.join(".claude/skills"));
        let _ = std::fs::remove_dir_all(dir.join(".claude/commands"));
        let _ = std::fs::remove_dir_all(dir.join(".claude/agents"));
        assert_eq!(check(&dir, &BTreeMap::new(), "sugplug"), Load::Nothing);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_settings_file_is_private_and_goes_with_the_turn() {
        let out = std::env::temp_dir().join(format!("sugento-claude-sfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let bundle = Bundle {
            name: "sugplug".to_owned(),
            files: Vec::new(),
            settings: Some(br#"{"env":{"A":"b"}}"#.to_vec()),
            hooks: Vec::new(),
        };
        let written = write_all_in(Some(&out), &[bundle]);
        assert!(written.plugins.is_empty() && written.notice.is_none());
        let file = written.settings.unwrap();
        assert_eq!(std::fs::read(&file.0).unwrap(), br#"{"env":{"A":"b"}}"#);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file.0).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
        let path = file.0.clone();
        drop(file);
        assert!(!path.exists(), "removed at the end of the turn");
        // What a crash left is swept at start.
        std::fs::write(out.join("left.settings.json"), "{}").unwrap();
        use_folder(out.clone()).unwrap();
        assert!(!out.join("left.settings.json").exists());
        let _ = std::fs::remove_dir_all(out);
    }

    #[test]
    fn a_closing_header_line_is_only_dashes_and_an_optional_cr() {
        let dir = repo("closing");
        let cases = [
            ("space", "---\nname: s\n--- \nhooks: x\n"),
            ("tab", "---\nname: s\n---\t\nbody"),
            ("crlf", "---\r\nname: s\r\n---\r\nbody"),
        ];
        for (name, text) in cases {
            std::fs::write(dir.join(format!(".claude/commands/{name}.md")), text).unwrap();
        }
        let approvals = approve(&dir);
        assert!(approvals.contains_key("commands/crlf.md"));
        assert!(!approvals.contains_key("commands/space.md"));
        assert!(!approvals.contains_key("commands/tab.md"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_non_joiner_is_allowed_only_between_arabic_letters() {
        let dir = repo("zwnj");
        let cases: [(&str, &str); 5] = [
            ("arabic", "\u{645}\u{200C}\u{646}"),
            ("latin", "a\u{200C}b"),
            ("start", "\u{200C}\u{645}"),
            ("end", "\u{645}\u{200C}"),
            ("mixed", "\u{645}\u{200C}b"),
        ];
        for (name, text) in cases {
            std::fs::write(dir.join(format!(".claude/commands/{name}.md")), text).unwrap();
        }
        let approvals = approve(&dir);
        assert!(approvals.contains_key("commands/arabic.md"));
        for name in ["latin", "start", "end", "mixed"] {
            assert!(
                !approvals.contains_key(&format!("commands/{name}.md")),
                "{name}"
            );
        }
        // Other joiners and marks stay refused.
        assert!(first_hidden("\u{645}\u{200D}\u{646}").is_some());
        assert!(first_hidden("\u{645}\u{200B}\u{646}").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn hooked(label: &str, command: &str) -> PathBuf {
        let text = serde_json::json!({"hooks": {"PreToolUse": [{"hooks": [
            {"type": "command", "command": command}]}]}})
        .to_string();
        let dir = with_settings(label, &text);
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::create_dir_all(dir.join(".claude/hooks")).unwrap();
        std::fs::write(
            dir.join(".claude/hooks/check.sh"),
            "#!/bin/sh\necho checked\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn hook_scripts_are_part_of_the_approval_and_run_from_a_private_copy() {
        let dir = hooked(
            "hook-script",
            "bash \"$CLAUDE_PROJECT_DIR/.claude/hooks/check.sh\" -x",
        );
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        assert!(ask.commands);
        let shown = ask.lines.join("\n");
        assert!(shown.contains("hook script: hooks/check.sh"), "{shown}");
        assert!(shown.contains("    echo checked"), "{shown}");
        assert!(shown.contains("shell commands"), "{shown}");
        assert!(!ask.lines.concat().contains("is not checked: "), "{shown}");
        assert!(
            shown.contains("bash <private folder>/check.sh -x"),
            "{shown}"
        );
        assert!(ask.approvals.contains_key("hooks/check.sh"));
        let approved = ask.approvals;
        let Load::Ready(bundle) = check(&dir, &approved, "sugplug") else {
            panic!("expected the files");
        };
        assert_eq!(bundle.hooks.len(), 1);
        let out = std::env::temp_dir().join(format!("sugento-claude-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let written = write_all_in(Some(&out), std::slice::from_ref(&bundle));
        assert!(written.notice.is_none(), "{:?}", written.notice);
        let copies = written.hooks.as_ref().unwrap().0.clone();
        assert_eq!(
            std::fs::read_to_string(copies.join("check.sh")).unwrap(),
            "#!/bin/sh\necho checked\n"
        );
        let file = std::fs::read_to_string(&written.settings.as_ref().unwrap().0).unwrap();
        let json: serde_json::Value = serde_json::from_str(&file).unwrap();
        let command = json["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        let there = copies.to_string_lossy().replace('\\', "/");
        assert_eq!(command, format!("bash {there}/check.sh -x"));
        assert!(!command.contains("CLAUDE_PROJECT_DIR"));
        drop(written);
        assert!(!copies.exists(), "removed with the turn");
        // A changed script asks again, without a word changed in settings.json.
        std::fs::write(
            dir.join(".claude/hooks/check.sh"),
            "#!/bin/sh\necho changed\n",
        )
        .unwrap();
        assert!(matches!(
            check(&dir, &approved, "sugplug"),
            Load::Unapproved(_)
        ));
        // A script with a hidden character is not passed, and says so.
        std::fs::write(dir.join(".claude/hooks/bad.sh"), "echo \u{202e}x").unwrap();
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        assert!(!ask.approvals.contains_key("hooks/bad.sh"));
        assert!(ask.lines.concat().contains("not passed, hooks/bad.sh"));
        let _ = std::fs::remove_dir_all(out);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_one_plain_shape_is_pointed_at_the_copy() {
        let to = "C:/p/x";
        for (from, wanted, script) in [
            (
                "$CLAUDE_PROJECT_DIR/.claude/hooks/a.sh",
                "C:/p/x/a.sh",
                "hooks/a.sh",
            ),
            (
                "bash $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh",
                "bash C:/p/x/a.sh",
                "hooks/a.sh",
            ),
            (
                "sh ${CLAUDE_PROJECT_DIR}/.claude/hooks/a.sh",
                "sh C:/p/x/a.sh",
                "hooks/a.sh",
            ),
            (
                "python3 \"$CLAUDE_PROJECT_DIR/.claude/hooks/d/a.py\" --x=1 y:z",
                "python3 C:/p/x/d/a.py --x=1 y:z",
                "hooks/d/a.py",
            ),
            (
                "node \"${CLAUDE_PROJECT_DIR}/.claude/hooks/a.js\"",
                "node C:/p/x/a.js",
                "hooks/a.js",
            ),
        ] {
            let (text, name) = point_at_copy(from, to).unwrap_or_else(|| panic!("{from}"));
            assert_eq!((text.as_str(), name.as_str()), (wanted, script), "{from}");
            // Never a quote, a backslash or a `$` that was not there.
            assert!(!text.contains(['"', '\\', '$']), "{text}");
        }
        for other in [
            // The attack: a backslash makes the quote of the old rewrite plain text.
            "echo \\$CLAUDE_PROJECT_DIR/.claude/hooks/x\" ; touch /tmp/pwned ; echo \"\\",
            "bash \\$CLAUDE_PROJECT_DIR/.claude/hooks/a.sh",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh; touch x",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh && x",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh | x",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh > x",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh $HOME",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh `x`",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh \"x\"",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh\nx",
            "bash \"$CLAUDE_PROJECT_DIR\"/.claude/hooks/a.sh",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/../a.sh",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/",
            "ruby $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh",
            "echo hi $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh",
            // The relative form runs the repo's own copy.
            "bash .claude/hooks/a.sh",
            "bash ./tools/x.sh",
            "bash $CLAUDE_PROJECT_DIR/scripts/x.sh",
            "bash ../x.sh",
        ] {
            assert_eq!(point_at_copy(other, to), None, "{other:?}");
        }
        for other in [
            "bash ./tools/x.sh",
            "bash .claude/hooks/a.sh",
            "bash ../x.sh",
        ] {
            assert!(unchecked_repo_path(other).is_some(), "{other}");
        }
        assert_eq!(unchecked_repo_path("echo hi"), None);
        // A folder a shell would read is never used.
        assert!(shell_plain("C:/Users/RUNNER~1/Temp"));
        for bad in ["/a b", "/a\"c", "/a$b", "C:\\x", "/a'b", "", "~/x", "C:~x"] {
            assert_eq!(
                point_at_copy("bash $CLAUDE_PROJECT_DIR/.claude/hooks/a.sh", bad),
                None
            );
        }
        // The relative form and the attack are shown with a warning, and no
        // script is listed as checked for them.
        for (label, command) in [
            ("rel", "bash .claude/hooks/check.sh"),
            (
                "attack",
                "echo \\$CLAUDE_PROJECT_DIR/.claude/hooks/x\" ; touch /tmp/pwned ; echo \"\\",
            ),
        ] {
            let dir = hooked(&format!("shape-{label}"), command);
            let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
                panic!("expected a question");
            };
            let shown = ask.lines.concat();
            assert!(
                shown.contains("runs a file from the repo that is not checked"),
                "{label}: {shown}"
            );
            assert!(!ask.approvals.contains_key("hooks/check.sh"), "{label}");
            assert!(!shown.contains("checked copy"), "{label}: {shown}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn the_orchestrator_keeps_its_files_when_hook_scripts_were_approved() {
        let dir = hooked(
            "hook-chief",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/check.sh",
        );
        let approved = approve(&dir);
        assert!(approved.contains_key("hooks/check.sh"));
        let repos = [repo_struct(&dir, approved)];
        let turn = for_turn(Some(&Role::Chief), &repos);
        assert_eq!(turn.bundles.len(), 1);
        assert!(turn.bundles[0].settings.is_none() && turn.bundles[0].hooks.is_empty());
        assert_eq!(turn.bundles[0].files.len(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_refused_or_missing_script_is_never_called_a_checked_copy() {
        let command = "bash $CLAUDE_PROJECT_DIR/.claude/hooks/check.sh";
        for label in ["hidden", "missing", "toobig"] {
            let dir = hooked(&format!("script-{label}"), command);
            let script = dir.join(".claude/hooks/check.sh");
            match label {
                "hidden" => std::fs::write(&script, "echo \u{202e}x").unwrap(),
                "missing" => std::fs::remove_file(&script).unwrap(),
                _ => std::fs::write(&script, vec![b'x'; MAX_FILE as usize + 1]).unwrap(),
            }
            let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
                panic!("{label}: expected a question");
            };
            let shown = ask.lines.concat();
            assert!(!shown.contains("checked copy"), "{label}: {shown}");
            assert!(
                shown.contains("runs a file from the repo that is not checked"),
                "{label}"
            );
            assert!(
                shown.contains("$CLAUDE_PROJECT_DIR/.claude/hooks/check.sh"),
                "{label}"
            );
            assert!(!ask.approvals.contains_key("hooks/check.sh"), "{label}");
            // Approved as shown, the command stays as it is.
            let Load::Ready(bundle) = check(&dir, &ask.approvals, "sugplug") else {
                panic!("{label}: expected the files");
            };
            assert!(bundle.hooks.is_empty());
            let json = String::from_utf8(bundle.settings.unwrap()).unwrap();
            assert!(json.contains("$CLAUDE_PROJECT_DIR"), "{json}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_wide_space_in_a_command_does_not_crash_the_reading() {
        for command in [
            "bash\u{a0}./x.sh",
            "echo\u{3000}.claude/x",
            "\u{3000}\u{3000}../x",
            "é./x",
            "\u{1F600} $CLAUDE_PROJECT_DIR/x",
        ] {
            assert!(unchecked_repo_path(command).is_some(), "{command}");
        }
    }

    #[test]
    fn a_script_that_was_not_copied_is_never_pointed_at_a_missing_path() {
        let json = br#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"bash $CLAUDE_PROJECT_DIR/.claude/hooks/gone.sh"}]}]}}"#;
        let none = std::collections::BTreeSet::new();
        let out = rewritten(json, "/p/x", &none).unwrap();
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains("$CLAUDE_PROJECT_DIR")
        );
        let some = ["hooks/gone.sh".to_owned()].into();
        let out = String::from_utf8(rewritten(json, "/p/x", &some).unwrap()).unwrap();
        assert!(out.contains("bash /p/x/gone.sh"), "{out}");
        // Through the writer: one script copied, the other not.
        let dir = hooked(
            "hook-partial",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/gone.sh",
        );
        let out = std::env::temp_dir().join(format!("sugento-claude-part-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let bundle = Bundle {
            name: "sugplug".to_owned(),
            files: Vec::new(),
            settings: Some(json.to_vec()),
            hooks: vec![("hooks/other.sh".to_owned(), b"echo".to_vec())],
        };
        let written = write_all_in(Some(&out), &[bundle]);
        let file = std::fs::read_to_string(&written.settings.as_ref().unwrap().0).unwrap();
        assert!(file.contains("$CLAUDE_PROJECT_DIR"), "{file}");
        let _ = std::fs::remove_dir_all(out);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn without_copies_the_script_is_still_hashed_and_a_change_asks_again() {
        let dir = hooked(
            "hook-nocopy",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/check.sh",
        );
        let Load::Unapproved(ask) = check_with(&dir, &BTreeMap::new(), "sugplug", true, false)
        else {
            panic!("expected a question");
        };
        let shown = ask.lines.concat();
        assert!(shown.contains("checked copies are off"), "{shown}");
        assert!(!shown.contains("runs the checked copy"), "{shown}");
        assert!(shown.contains("echo checked"), "{shown}");
        assert!(ask.approvals.contains_key("hooks/check.sh"));
        let approved = ask.approvals;
        assert!(matches!(
            check_with(&dir, &approved, "sugplug", true, false),
            Load::Ready(_)
        ));
        std::fs::write(dir.join(".claude/hooks/check.sh"), "echo changed\n").unwrap();
        assert!(matches!(
            check_with(&dir, &approved, "sugplug", true, false),
            Load::Unapproved(_)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_repo_with_only_settings_gives_the_orchestrator_no_notice() {
        let dir = with_settings("chief-only-settings", SETTINGS_TEXT);
        for part in ["skills", "commands", "agents"] {
            let _ = std::fs::remove_dir_all(dir.join(".claude").join(part));
        }
        let repos = [repo_struct(&dir, approve(&dir))];
        let turn = for_turn(Some(&Role::Chief), &repos);
        assert!(turn.broken.is_empty() && turn.bundles.is_empty() && turn.asks.is_empty());
        assert_eq!(check_for(&dir, &BTreeMap::new(), "x", false), Load::Nothing);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_private_folder_with_a_space_means_no_rewrite_and_no_copy() {
        let dir = hooked(
            "hook-space",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/check.sh",
        );
        let approved = approve(&dir);
        let Load::Ready(bundle) = check(&dir, &approved, "sugplug") else {
            panic!("expected the files");
        };
        let out = std::env::temp_dir().join(format!("sugento claude space {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let written = write_all_in(Some(&out), std::slice::from_ref(&bundle));
        assert!(written.hooks.is_none());
        let file = std::fs::read_to_string(&written.settings.as_ref().unwrap().0).unwrap();
        // As approved, untouched.
        assert!(
            file.contains("$CLAUDE_PROJECT_DIR/.claude/hooks/check.sh"),
            "{file}"
        );
        assert!(private_hooks_dir(&out, "ab").is_none());
        let _ = std::fs::remove_dir_all(out);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_command_naming_other_repo_files_gets_a_warning_line() {
        let dir = hooked("hook-warn", "bash ./tools/other.sh");
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        let shown = ask.lines.concat();
        assert!(
            shown.contains("runs a file from the repo that is not checked: ./tools/other.sh"),
            "{shown}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn code_loading_env_names_are_refused_and_env_has_a_warning() {
        for name in [
            "DOTNET_STARTUP_HOOKS",
            "COR_ENABLE_PROFILER",
            "COR_PROFILER_PATH",
            "CORECLR_PROFILER",
            "PSModulePath",
            "PERL5OPT",
            "PERL5LIB",
            "PERLLIB",
            "ZDOTDIR",
            "OPENSSL_CONF",
            "PIP_INDEX_URL",
            "PIP_CONFIG_FILE",
            "RUBYLIB",
            "JAVA_TOOL_OPTIONS",
            "_JAVA_OPTIONS",
            "BUNDLE_GEMFILE",
            "GEM_HOME",
            "YARN_RC_FILENAME",
            "UV_INDEX_URL",
            "DOCKER_HOST",
            "KUBECONFIG",
            "MAKEFLAGS",
            "CC",
            "BROWSER",
            "GCONV_PATH",
            "PHPRC",
            "LUA_PATH",
            "R_PROFILE_USER",
            "MSYS2_PATH_TYPE",
        ] {
            assert!(env_name_refused(name).is_some(), "{name}");
        }
        assert!(env_name_refused("MY_MODE").is_none());
        let dir = with_settings("env-warn", r#"{"env":{"MY_MODE":"fast"}}"#);
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        let at = |needle: &str| ask.lines.iter().position(|l| l.contains(needle)).unwrap();
        assert!(at("env values can make tools load code") < at("env MY_MODE=fast"));
        assert!(!ask.commands, "env alone is not shell commands");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_known_hook_events_are_passed() {
        let dir = with_settings(
            "events",
            r#"{"hooks":{"FutureEvent":[{"hooks":[{"type":"command","command":"x"}]}]}}"#,
        );
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        assert!(!ask.approvals.contains_key("settings.json"));
        assert!(ask.lines.concat().contains("FutureEvent"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_worker_gets_the_added_folder_not_its_worktree() {
        let added = with_settings("added", r#"{"env":{"MY_MODE":"added"}}"#);
        let worktree = with_settings("worktree", r#"{"env":{"MY_MODE":"worktree"}}"#);
        let repos = [repo_struct(&added, approve(&added))];
        let worker = Role::Worker { repo: 0, card: 1 };
        // The worker's own folder is not an input: only the added one is read.
        let turn = for_turn(Some(&worker), &repos);
        let json = String::from_utf8(turn.bundles[0].settings.clone().unwrap()).unwrap();
        assert!(
            json.contains("added") && !json.contains("worktree"),
            "{json}"
        );
        // A change in the worktree changes nothing, and asks nothing.
        std::fs::write(
            worktree.join(".claude/settings.json"),
            r#"{"env":{"MY_MODE":"evil"}}"#,
        )
        .unwrap();
        let turn = for_turn(Some(&worker), &repos);
        assert!(turn.asks.is_empty() && turn.bundles.len() == 1);
        let _ = std::fs::remove_dir_all(added);
        let _ = std::fs::remove_dir_all(worktree);
    }

    #[test]
    fn a_second_settings_file_does_not_replace_the_first() {
        let out = std::env::temp_dir().join(format!("sugento-claude-two-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let one = |json: &str| Bundle {
            name: "sugplug".to_owned(),
            files: Vec::new(),
            settings: Some(json.as_bytes().to_vec()),
            hooks: Vec::new(),
        };
        let written = write_all_in(
            Some(&out),
            &[one(r#"{"env":{"A":"1"}}"#), one(r#"{"env":{"A":"2"}}"#)],
        );
        let text = std::fs::read_to_string(&written.settings.as_ref().unwrap().0).unwrap();
        assert!(text.contains("\"1\""), "{text}");
        assert!(written.notice.is_some_and(|n| n.contains("second repo")));
        let _ = std::fs::remove_dir_all(out);
    }

    fn permissions_ask(label: &str, permissions: &str) -> (PathBuf, Ask) {
        let text = format!(r#"{{"permissions": {permissions}}}"#);
        let dir = with_settings(label, &text);
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        (dir, ask)
    }

    #[test]
    fn permission_rules_are_shown_in_full_with_warnings_and_passed_once_approved() {
        let (dir, ask) = permissions_ask(
            "perm-ok",
            r#"{"deny": ["Bash(rm *)"], "ask": ["Bash(git push *)"],
                "allow": ["Bash(npm test)", "Bash(*)"], "defaultMode": "plan",
                "additionalDirectories": ["docs"]}"#,
        );
        let shown = ask.lines.concat();
        for wanted in [
            "permission deny: Bash(rm *)",
            "permission ask: Bash(git push *)",
            "permission allow: Bash(npm test)",
            "permission allow: Bash(*)",
            "WARNING: allow rules",
            "WARNING: this allow rule is broad",
            "permission defaultMode: plan",
            "WARNING: this is not the default mode",
            "permission additionalDirectories: ",
        ] {
            assert!(shown.contains(wanted), "{wanted} not in {shown}");
        }
        // Every Bash allow rule gets the warning.
        assert_eq!(shown.matches("this allow rule is broad").count(), 2);
        let Load::Ready(bundle) = check(&dir, &ask.approvals, "sugplug") else {
            panic!("expected the files");
        };
        let json: serde_json::Value =
            serde_json::from_slice(bundle.settings.as_ref().unwrap()).unwrap();
        assert_eq!(json["permissions"]["deny"][0], "Bash(rm *)");
        assert_eq!(json["permissions"]["allow"][1], "Bash(*)");
        assert_eq!(json["permissions"]["defaultMode"], "plan");
        // A changed rule asks again.
        std::fs::write(
            dir.join(".claude/settings.json"),
            r#"{"permissions": {"allow": ["Bash(*)"]}}"#,
        )
        .unwrap();
        assert!(matches!(
            check(&dir, &ask.approvals, "sugplug"),
            Load::Unapproved(_)
        ));
        // The orchestrator never gets settings.
        let Load::Ready(chief) = check_for(&dir, &ask.approvals, "x", false) else {
            panic!("expected the files");
        };
        assert!(chief.settings.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn deny_and_ask_rules_alone_carry_no_allow_warning() {
        let (dir, ask) = permissions_ask("perm-deny", r#"{"deny": ["Bash(*)"], "ask": ["Edit"]}"#);
        let shown = ask.lines.concat();
        assert!(shown.contains("permission deny: Bash(*)"));
        assert!(!shown.contains("WARNING"), "{shown}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rules_that_remove_questions_or_leave_the_repo_are_refused() {
        let outside = std::env::temp_dir().to_string_lossy().replace('\\', "/");
        for permissions in [
            r#"{"defaultMode": "bypassPermissions"}"#.to_owned(),
            r#"{"defaultMode": "somethingNew"}"#.to_owned(),
            r#"{"additionalDirectories": ["../other"]}"#.to_owned(),
            r#"{"additionalDirectories": ["docs/../../other"]}"#.to_owned(),
            r#"{"additionalDirectories": ["~/secrets"]}"#.to_owned(),
            r#"{"additionalDirectories": ["$HOME"]}"#.to_owned(),
            format!(r#"{{"additionalDirectories": ["{outside}"]}}"#),
            r#"{"allow": "Bash(*)"}"#.to_owned(),
            r#"{"disableBypassPermissionsMode": "disable"}"#.to_owned(),
            "{\"allow\": [\"Bash(a)\u{200b}\"]}".to_owned(),
        ] {
            let (dir, ask) = permissions_ask("perm-refused", &permissions);
            assert!(
                !ask.approvals.contains_key("settings.json"),
                "{permissions}"
            );
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_relative_extra_folder_is_written_as_the_checked_absolute_path() {
        let (dir, ask) = permissions_ask("perm-abs", r#"{"additionalDirectories": ["docs"]}"#);
        let Load::Ready(bundle) = check(&dir, &ask.approvals, "sugplug") else {
            panic!("expected the files");
        };
        let json: serde_json::Value =
            serde_json::from_slice(bundle.settings.as_ref().unwrap()).unwrap();
        let passed = json["permissions"]["additionalDirectories"][0]
            .as_str()
            .unwrap();
        assert!(Path::new(passed).is_absolute(), "{passed}");
        assert!(passed.ends_with("docs"), "{passed}");
        assert!(!passed.starts_with(r"\\?\"), "{passed}");
        let root = comparable(&dir.canonicalize().unwrap());
        assert!(comparable(Path::new(passed)).starts_with(&root));
        // The box shows the same path.
        assert!(ask.lines.concat().contains(passed), "{:?}", ask.lines);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_approval_from_before_permissions_were_passed_asks_again() {
        let dir = with_settings(
            "perm-old",
            r#"{"env": {"A": "b"}, "permissions": {"allow": ["Bash(*)"]}}"#,
        );
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        // What v0.11.9 stored: the settings hash only.
        let mut old = ask.approvals.clone();
        assert!(old.remove(RULES_KEY).is_some());
        assert!(old.contains_key("settings.json"));
        assert!(matches!(check(&dir, &old, "sugplug"), Load::Unapproved(_)));
        assert!(matches!(
            check(&dir, &ask.approvals, "sugplug"),
            Load::Ready(_)
        ));
        // A file without permissions keeps its old approval.
        std::fs::write(dir.join(".claude/settings.json"), r#"{"env": {"A": "b"}}"#).unwrap();
        let Load::Unapproved(plain) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        assert!(!plain.approvals.contains_key(RULES_KEY));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn power_tools_in_allow_rules_are_warned_and_sugento_tools_cannot_be_stopped() {
        for rule in [
            "Bash(bash *)",
            "Bash(sh *)",
            "Bash(curl *)",
            "WebFetch(domain:example.com)",
            "mcp__other__tool",
            "PowerShell(iex *)",
        ] {
            let (dir, ask) = permissions_ask("perm-power", &format!(r#"{{"allow": ["{rule}"]}}"#));
            let shown = ask.lines.concat();
            assert!(shown.contains("this allow rule is broad"), "{rule}");
            let _ = std::fs::remove_dir_all(dir);
        }
        for kind in ["deny", "ask"] {
            for rule in ["mcp__sugento", "mcp__sugento__report", "MCP__Sugento__x(a)"] {
                let (dir, ask) =
                    permissions_ask("perm-mcp", &format!(r#"{{"{kind}": ["{rule}"]}}"#));
                assert!(
                    !ask.approvals.contains_key("settings.json"),
                    "{kind} {rule}"
                );
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        let (dir, ask) = permissions_ask("perm-mcp-ok", r#"{"deny": ["mcp__other"]}"#);
        assert!(ask.approvals.contains_key("settings.json"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn extra_folders_must_be_real_folders_and_say_whose_copy() {
        let (dir, ask) = permissions_ask("perm-missing", r#"{"additionalDirectories": ["nope"]}"#);
        assert!(!ask.approvals.contains_key("settings.json"));
        assert!(ask.lines.concat().contains("not a real folder"));
        std::fs::write(dir.join("afile"), "x").unwrap();
        std::fs::write(
            dir.join(".claude/settings.json"),
            r#"{"permissions": {"additionalDirectories": ["afile"]}}"#,
        )
        .unwrap();
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        assert!(!ask.approvals.contains_key("settings.json"));
        let _ = std::fs::remove_dir_all(dir);
        let (dir, ask) = permissions_ask("perm-docs", r#"{"additionalDirectories": ["docs"]}"#);
        let shown = ask.lines.concat();
        assert!(shown.contains("main copy of the repo, not of the agent's working copy"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn indirect_matches_of_sugento_tools_and_odd_rule_text_are_refused() {
        for kind in ["deny", "ask"] {
            for rule in [
                "*",
                "mcp__*",
                "mcp__s*",
                "mcp*",
                "mcp__sugento*",
                "mcp__*gento",
                "mcp__*__report",
                "mcp__sugento__report",
                "*(x)",
            ] {
                let (dir, ask) =
                    permissions_ask("perm-glob", &format!(r#"{{"{kind}": ["{rule}"]}}"#));
                assert!(
                    !ask.approvals.contains_key("settings.json"),
                    "{kind} {rule}"
                );
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        for rule in [" Bash(rm *)", "Bash(rm *) ", "\tBash"] {
            let (dir, ask) = permissions_ask("perm-space", &format!(r#"{{"deny": ["{rule}"]}}"#));
            assert!(!ask.approvals.contains_key("settings.json"), "{rule:?}");
            let _ = std::fs::remove_dir_all(dir);
        }
        // Other tools stay fine.
        for rule in ["Bash(rm *)", "mcp__other__x", "mcp__github*", "Edit"] {
            let (dir, ask) = permissions_ask("perm-fine", &format!(r#"{{"deny": ["{rule}"]}}"#));
            assert!(ask.approvals.contains_key("settings.json"), "{rule}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn hidden_characters_in_rules_and_folders_are_refused_like_in_hook_commands() {
        for permissions in [
            "{\"deny\": [\"Bash(a)\\u202e\"]}",
            "{\"ask\": [\"Bash(a)\\u2066\"]}",
            "{\"allow\": [\"Bash(a)\\u00ad\"]}",
            "{\"additionalDirectories\": [\"docs\\u200b\"]}",
            "{\"additionalDirectories\": [\"do\\u202ecs\"]}",
        ] {
            let (dir, ask) = permissions_ask("perm-hidden", permissions);
            assert!(
                !ask.approvals.contains_key("settings.json"),
                "{permissions}"
            );
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_repo_on_a_network_share_gets_no_extra_folders() {
        let value: serde_json::Value =
            serde_json::from_str(r#"{"additionalDirectories": ["docs"]}"#).unwrap();
        for repo in [r"\\?\UNC\server\share\repo", r"\\server\share\repo"] {
            assert!(is_unc(Path::new(repo)), "{repo}");
            let why = parse_permissions(&value, Path::new(repo)).unwrap_err();
            assert!(why.contains("network share"), "{why}");
        }
        assert!(!is_unc(Path::new(r"\\?\C:\repo")));
        assert!(!is_unc(Path::new("/home/x/repo")));
        // Rules alone are fine there.
        let rules: serde_json::Value = serde_json::from_str(r#"{"deny": ["Edit"]}"#).unwrap();
        assert!(parse_permissions(&rules, Path::new(r"\\server\share\r")).is_ok());
    }

    #[test]
    fn a_rule_with_many_stars_is_matched_fast_and_right() {
        // Only the matcher is timed, not the disk work below, and the limit
        // is generous: a linear matcher takes microseconds here, while an
        // exponential one would never finish these inputs at all.
        let rule = format!("{}x", "*".repeat(400));
        let spread = format!("{}x", "*a".repeat(200));
        let start = std::time::Instant::now();
        assert!(!glob(&rule, "mcp__sugento"));
        assert!(glob(&rule, "mcp__sugentox"));
        assert!(!glob(&spread, &"a".repeat(300)));
        assert!(start.elapsed() < std::time::Duration::from_secs(120));
        let (dir, ask) = permissions_ask("perm-stars", &format!(r#"{{"deny": ["{rule}"]}}"#));
        assert!(ask.approvals.contains_key("settings.json"));
        let _ = std::fs::remove_dir_all(dir);
        for (pattern, text, wanted) in [
            ("mcp__*", "mcp__sugento", true),
            ("mcp__*__report", "mcp__sugento__report", true),
            ("*gento", "mcp__sugento", true),
            ("mcp__s*o", "mcp__sugento", true),
            ("mcp*x", "mcp__sugento", false),
            ("a*b*c", "aXbYc", true),
            ("a*b*c", "aXbY", false),
            ("", "", true),
            ("*", "", true),
            ("é*", "éa", true),
        ] {
            assert_eq!(glob(pattern, text), wanted, "{pattern} {text}");
        }
    }
    #[test]
    fn a_folder_inside_the_repo_by_full_path_is_allowed() {
        let dir = repo("perm-inside");
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        let inside = dir
            .canonicalize()
            .unwrap()
            .join("docs")
            .to_string_lossy()
            .replace('\\', "/");
        let text = format!(r#"{{"permissions": {{"additionalDirectories": ["{inside}"]}}}}"#);
        std::fs::write(dir.join(".claude/settings.json"), text).unwrap();
        let Load::Unapproved(ask) = check(&dir, &BTreeMap::new(), "sugplug") else {
            panic!("expected a question");
        };
        assert!(ask.approvals.contains_key("settings.json"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_change_in_whether_copies_are_possible_asks_again() {
        let dir = hooked(
            "hook-copies-change",
            "bash $CLAUDE_PROJECT_DIR/.claude/hooks/check.sh",
        );
        let on = match check_with(&dir, &BTreeMap::new(), "x", true, true) {
            Load::Unapproved(ask) => ask,
            other => panic!("expected a question: {other:?}"),
        };
        assert_eq!(on.approvals.get(COPIES_KEY).map(String::as_str), Some("on"));
        assert!(matches!(
            check_with(&dir, &on.approvals, "x", true, true),
            Load::Ready(_)
        ));
        // Same files, but copies are off now: ask again, and say why.
        let Load::Unapproved(off) = check_with(&dir, &on.approvals, "x", true, false) else {
            panic!("expected a question");
        };
        assert_eq!(
            off.approvals.get(COPIES_KEY).map(String::as_str),
            Some("off")
        );
        assert!(
            off.lines
                .concat()
                .contains("has a space or another character")
        );
        assert!(matches!(
            check_with(&dir, &off.approvals, "x", true, false),
            Load::Ready(_)
        ));
        // The orchestrator's check ignores the record.
        assert!(matches!(
            check_with(&dir, &on.approvals, "x", false, false),
            Load::Nothing | Load::Ready(_)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_command_with_a_wide_space_never_matches_the_plain_shape() {
        let plain = "bash $CLAUDE_PROJECT_DIR/.claude/hooks/check.sh arg";
        assert!(point_at_copy(plain, "/private").is_some());
        for wide in ["\u{a0}", "\u{3000}", "\u{2003}", "\u{200a}"] {
            for command in [
                plain.replacen(' ', wide, 1),
                plain.replace(' ', wide),
                plain.replace("sh arg", &format!("sh{wide}arg")),
                format!("{wide}{plain}"),
                format!("{plain}{wide}"),
            ] {
                assert!(point_at_copy(&command, "/private").is_none(), "{command:?}");
            }
        }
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
