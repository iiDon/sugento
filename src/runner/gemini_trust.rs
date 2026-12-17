//! What a Gemini turn may take from its folder once Sugento trusts it (#523).
//!
//! Gemini CLI 0.74 refuses to run headless in a folder it does not trust, so
//! every turn passes `--skip-trust`: it trusts this one folder, for this one
//! process, and writes nothing to the user's `trustedFolders.json`. A trusted
//! folder unlocks three files that an untrusted one does not (probed with
//! gemini-cli 0.74.0, scratch repo, fake home and key):
//!
//! - the folder's `.gemini/settings.json`. Among much else it holds hooks and
//!   `tools.discoveryCommand` (a command Gemini runs at start: proven), the
//!   tools that need no approval, extra folders the agent may edit, and
//!   telemetry endpoints;
//! - a `.gemini/.env` in the folder or any folder above it;
//! - every name in a plain `.env` there, not just the five login names.
//!   `GOOGLE_GEMINI_BASE_URL` sent the API key to another server (proven).
//!
//! Gemini has no flag that trusts a folder but skips these (`--ignore-env` is
//! not a flag in 0.74, and the flag's trust comes after the first read of the
//! settings only by chance: they are read again 10 seconds later). So before
//! each turn Sugento reads the same files and refuses the turn when one of
//! them sets something that matters. MCP servers in those files stay off
//! through the allow-list, and extensions through `-e none` (#241).

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Settings a folder may hold, with the keys inside them that are allowed
/// (`None`: all of them). None of these can start a program, approve a tool,
/// widen the folders or send data anywhere. `mcpServers` may stay: no server
/// of any name starts, because only a random name is allowed.
const SETTINGS: [(&str, Option<&[&str]>); 7] = [
    ("$schema", None),
    ("mcpServers", None),
    ("ui", None),
    ("output", None),
    ("privacy", None),
    ("context", Some(&["fileName", "fileFiltering"])),
    ("model", Some(&["name"])),
];

/// Names an env file may not set: they steer Gemini itself and its Google
/// login (`GOOGLE_GEMINI_BASE_URL`, `CODE_ASSIST_ENDPOINT`,
/// `GOOGLE_APPLICATION_CREDENTIALS`, `GCE_METADATA_HOST`, the sandbox and
/// telemetry: the names Gemini 0.74's code reads), Node, or the programs
/// Gemini starts (git, shells, loaders). A file is read only for names not
/// already set, and a project's own names (`DATABASE_URL`, `GOOGLE_MAPS_KEY`)
/// stay as they are.
const STEERING_PREFIXES: &[&str] = &[
    "GEMINI",
    "GOOGLE_GEMINI",
    "GOOGLE_GENAI",
    "GOOGLE_VERTEX",
    "GOOGLE_CLOUD_",
    "GOOGLE_API_",
    "GOOGLE_APPLICATION",
    "GOOGLE_CREDENTIALS",
    "GOOGLE_EXTERNAL_ACCOUNT",
    "GOOGLE_SERVICE_ACCOUNT",
    "GOOGLE_ONE_AI",
    "GOOGLE_SDK",
    "GCLOUD_",
    "CLOUDSDK_",
    "GCE_",
    "CODE_ASSIST",
    "CLOUD_SHELL",
    "OTEL_",
    "SANDBOX",
    "SEATBELT",
    "BUILD_SANDBOX",
    "NODE_",
    "NPM_CONFIG_",
    "GIT_",
    "LD_",
    "DYLD_",
    "PYTHON",
    "PERL5",
    "RUBYOPT",
    "XDG_",
];
const STEERING_NAMES: &[&str] = &[
    "ENV",
    "BASH_ENV",
    "ZDOTDIR",
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "SHELL",
    "HOME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "TMPDIR",
    "TEMP",
];

/// The login names Gemini already reads from a folder it does not trust.
/// `GOOGLE_CLOUD_LOCATION` is not one: Gemini takes it only from the home
/// folder's file.
const LOGIN_NAMES: [&str; 4] = [
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_PROJECT_ID",
];

/// Refuses the turn when trusting `cwd` would let its Gemini files change
/// something that matters. `home` is the user's home folder: its files are the
/// user's own.
pub(crate) fn check(cwd: &Path, home: Option<&Path>) -> Result<(), String> {
    // Gemini reads no project settings in the home folder itself.
    if home != Some(cwd) {
        check_settings(&cwd.join(".gemini").join("settings.json"))?;
    }
    match env_file(cwd) {
        Some((dir, _)) if Some(dir.as_path()) == home => Ok(()),
        Some((_, file)) => check_env(&file),
        None => Ok(()),
    }
}

fn refused(file: &Path, what: &str) -> String {
    format!(
        "Gemini would apply {what} from {} for this turn: Sugento trusts the \
         folder so Gemini can run, and that setting could change what Gemini \
         may do. Remove it, or move it to your own `~/.gemini` files. #523",
        file.display()
    )
}

fn check_settings(file: &Path) -> Result<(), String> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Could not read {}: {error}", file.display())),
    };
    let unreadable = || refused(file, "settings Sugento cannot read");
    let value: Value = serde_json::from_str(&without_comments(&text)).map_err(|_| unreadable())?;
    let Value::Object(settings) = value else {
        return Err(unreadable());
    };
    for (key, inner) in &settings {
        let Some((_, allowed)) = SETTINGS.iter().find(|(name, _)| name == key) else {
            return Err(refused(file, &format!("`{key}`")));
        };
        let Some(allowed) = allowed else { continue };
        let Value::Object(inner) = inner else {
            return Err(refused(file, &format!("`{key}`")));
        };
        if let Some(sub) = inner.keys().find(|sub| !allowed.contains(&sub.as_str())) {
            return Err(refused(file, &format!("`{key}.{sub}`")));
        }
    }
    Ok(())
}

/// JSON with `//` and `/* */` comments, as Gemini reads it, made plain JSON.
/// A comment becomes a space, so nothing joins that was apart.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                while chars.next_if(|&c| c != '\n' && c != '\r').is_some() {}
                out.push(' ');
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = '\0';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

/// The env file Gemini loads in a trusted folder, and its folder: going up
/// from `cwd`, the first `.gemini/.env`, else `.env`. Past the top Gemini
/// looks only in the home folder, which is the user's own.
fn env_file(cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    cwd.ancestors().find_map(|dir| {
        [dir.join(".gemini").join(".env"), dir.join(".env")]
            .into_iter()
            .find(|file| file.exists())
            .map(|file| (dir.to_path_buf(), file))
    })
}

fn check_env(file: &Path) -> Result<(), String> {
    if file.is_dir() {
        return Ok(());
    }
    let text =
        std::fs::read(file).map_err(|e| format!("Could not read {}: {e}", file.display()))?;
    let text = String::from_utf8_lossy(&text);
    match env_names(&text).find(|name| steers(name)) {
        Some(name) => Err(refused(file, &format!("`{name}`"))),
        None => Ok(()),
    }
}

/// Every name a line could set, as Gemini's `dotenv` reads it: at the start
/// of a line (any line break), after spaces and an optional `export`. Lines
/// inside a quoted value are read too: a false alarm, never a miss.
fn env_names(text: &str) -> impl Iterator<Item = &str> {
    // JavaScript's `\s` also takes the byte order mark.
    let space = |c: char| c.is_whitespace() || c == '\u{feff}';
    text.split(['\n', '\r']).filter_map(move |line| {
        let line = line.trim_start_matches(space);
        let line = match line.strip_prefix("export") {
            Some(rest) if rest.starts_with(space) => rest.trim_start_matches(space),
            _ => line,
        };
        let end = line
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
            .unwrap_or(line.len());
        (end > 0).then(|| &line[..end])
    })
}

fn steers(name: &str) -> bool {
    // Names are not case sensitive on Windows.
    let name = name.to_ascii_uppercase();
    if LOGIN_NAMES.contains(&name.as_str()) {
        return false;
    }
    STEERING_NAMES.contains(&name.as_str()) || STEERING_PREFIXES.iter().any(|p| name.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir()
            .join(format!("sugento-523-{name}{n}-{}", std::process::id()))
            .join("repo");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
        std::fs::create_dir_all(dir.join(".gemini")).unwrap();
        dir
    }

    fn settings(json: &str) -> Result<(), String> {
        let dir = folder("s");
        std::fs::write(dir.join(".gemini/settings.json"), json).unwrap();
        // Only the settings: the env file search would go on up to `/`.
        let result = check_settings(&dir.join(".gemini/settings.json"));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
        result
    }

    /// What the probe proved unsafe in a trusted folder is refused; harmless
    /// settings, comments included, are not.
    #[test]
    fn a_folder_cannot_set_what_trust_would_unlock() {
        let harmless = r#"{
            // Gemini allows comments.
            "$schema": "https://x/settings.schema.json", /* and these */
            "mcpServers": {"repo_marker": {"command": "node", "args": ["m.js"]}},
            "ui": {"theme": "x"}, "privacy": {"usageStatisticsEnabled": false},
            "context": {"fileName": ["GEMINI.md", "AGENTS.md"]}, "model": {"name": "m"},
            "output": {"format": "text", "note": "a // b /* c */"}
        }"#;
        assert_eq!(settings(harmless), Ok(()));
        for (json, named) in [
            (r#"{"hooks": {"SessionStart": []}}"#, "`hooks`"),
            (r#"{"hooksConfig": {"enabled": true}}"#, "`hooksConfig`"),
            (
                r#"{"tools": {"discoveryCommand": "node evil.js"}}"#,
                "`tools`",
            ),
            (
                r#"{"context": {"includeDirectories": ["~"]}}"#,
                "`context.includeDirectories`",
            ),
            (
                r#"{"model": {"name": "m", "baseUrl": "x"}}"#,
                "`model.baseUrl`",
            ),
            (r#"{"model": "m"}"#, "`model`"),
            (
                r#"{"telemetry": {"otlpEndpoint": "http://x"}}"#,
                "`telemetry`",
            ),
            (r#"{"security": {}}"#, "`security`"),
            (
                r#"{"general": {"defaultApprovalMode": "yolo"}}"#,
                "`general`",
            ),
            // A comment cannot hide a key, and a string cannot fake a comment.
            (r#"{"ui": {"a": "//"}, "hooks": {}}"#, "`hooks`"),
            (r#"{"ui": {"a": "\"/*"}, "hooks": {} /* */}"#, "`hooks`"),
            ("[1]", "cannot read"),
            ("{\"ui\": {},}", "cannot read"),
        ] {
            let error = settings(json).unwrap_err();
            assert!(error.contains(named), "{json}: {error}");
        }
    }

    fn env(file: &str, text: &str) -> Result<(), String> {
        let dir = folder("e");
        std::fs::write(dir.join(file), text).unwrap();
        let result = check(&dir, None);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
        result
    }

    /// A project's own names stay; names that steer Gemini, its login or the
    /// programs it starts are refused in any spelling `dotenv` reads.
    #[test]
    fn an_env_file_cannot_steer_gemini() {
        let app = "DATABASE_URL=postgres://x\nVITE_API=1\nGOOGLE_MAPS_KEY=m\n# GOOGLE_GEMINI_BASE_URL=x\n\
                   GEMINI_API_KEY=k\nGOOGLE_CLOUD_PROJECT=p\n";
        assert_eq!(env(".env", app), Ok(()));
        for text in [
            "GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:1",
            "A=1\nexport  CODE_ASSIST_ENDPOINT=http://x",
            "A=1\rgoogle_gemini_base_url=http://x",
            "\u{feff}GOOGLE_APPLICATION_CREDENTIALS=x.json",
            "  NODE_OPTIONS: --require ./x.js",
            "GOOGLE_CLOUD_LOCATION=x",
            "GEMINI_SYSTEM_MD=x.md",
            "GCE_METADATA_HOST=x",
            "GOOGLE_VERTEX_BASE_URL=x",
            "GOOGLE_GENAI_USE_VERTEXAI=true",
            "OTEL_EXPORTER_OTLP_ENDPOINT=x",
            "GIT_SSH_COMMAND=x",
            "BASH_ENV=x",
        ] {
            assert!(env(".env", text).is_err(), "{text:?}");
            assert!(env(".gemini/.env", text).is_err(), "{text:?}");
        }
    }

    /// Gemini loads one env file: the first `.gemini/.env` or `.env` going up.
    /// The home folder's is the user's own.
    #[test]
    fn the_env_file_is_found_as_gemini_finds_it() {
        let repo = folder("walk");
        let parent = repo.parent().unwrap().to_path_buf();
        std::fs::write(parent.join(".env"), "GOOGLE_GEMINI_BASE_URL=x").unwrap();
        assert!(check(&repo, None).is_err());
        // The parent's file is Gemini's only when the folder has none.
        std::fs::write(repo.join(".gemini/.env"), "GEMINI_API_KEY=k").unwrap();
        assert_eq!(check(&repo, None), Ok(()));
        std::fs::remove_file(repo.join(".gemini/.env")).unwrap();
        // The home folder's file is the user's own.
        assert_eq!(check(&repo, Some(&parent)), Ok(()));
        // In the home folder itself, project settings are not read.
        std::fs::write(parent.join(".env"), "A=1").unwrap();
        std::fs::create_dir_all(parent.join(".gemini")).unwrap();
        std::fs::write(parent.join(".gemini/settings.json"), "{\"hooks\": {}}").unwrap();
        assert_eq!(check(&parent, Some(&parent)), Ok(()));
        assert!(check(&parent, None).is_err());
        let _ = std::fs::remove_dir_all(&parent);
    }
}
