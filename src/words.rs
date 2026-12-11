//! The glossary: how internal names read on screen.
//!
//! - Orchestrator: the one agent you talk to.
//! - Team lead: runs the workers of one repo.
//! - Worker: does one task.
//! - A model reads like its product name: "Sonnet 5.5" on a chip,
//!   "Claude Sonnet 5.5" in full.

use crate::model::{ModelSpec, Provider};

/// What each short Claude name runs today. The CLI moves them to newer
/// models by itself, so update this list when it does.
const CLAUDE_MODELS: [(&str, &str); 4] = [
    ("fable", "Fable 5.2"),
    ("opus", "Opus 5.5"),
    ("sonnet", "Sonnet 5.5"),
    ("haiku", "Haiku 5.5"),
];

/// The name of a tool.
pub fn tool(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude",
        Provider::Codex => "Codex",
        Provider::Gemini => "Gemini",
    }
}

/// The initial that stands for a tool. The companies' logos may only be
/// used with their permission, so the app shows these instead.
pub fn initial(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "C",
        Provider::Codex => "Cx",
        Provider::Gemini => "G",
    }
}

/// The short name of a model, for next to its tool's initial:
/// `claude:sonnet` is "Sonnet 5.5".
pub fn model(spec: &ModelSpec) -> String {
    let model = spec.model.as_str();
    if model.is_empty() {
        return tool(spec.provider).to_owned();
    }
    match spec.provider {
        Provider::Claude => {
            if let Some((_, name)) = CLAUDE_MODELS.iter().find(|(short, _)| *short == model) {
                return (*name).to_owned();
            }
            // A full id, such as `claude-opus-5-5`, perhaps with a date.
            let Some(id) = model.strip_prefix("claude-") else {
                return model.to_owned();
            };
            // The family and the version come in either order:
            // `opus-5-5` and `3-5-sonnet`. A date is too long for either.
            let digits = |p: &str| p.chars().all(|c| c.is_ascii_digit());
            let Some(family) = id.split('-').find(|p| !p.is_empty() && !digits(p)) else {
                return model.to_owned();
            };
            let version: Vec<&str> = id
                .split('-')
                .filter(|p| p.len() < 3 && !p.is_empty() && digits(p))
                .collect();
            format!("{} {}", capital(family), version.join("."))
                .trim()
                .to_owned()
        }
        // "Pro" alone says nothing.
        Provider::Gemini if model.chars().all(char::is_alphabetic) => {
            format!("Gemini {}", capital(model))
        }
        Provider::Codex => match model.strip_prefix("gpt-") {
            Some(version) => format!("GPT-{version}"),
            None => model.to_owned(),
        },
        Provider::Gemini => model.to_owned(),
    }
}

/// The name with its tool, for where there is no initial: "Claude Sonnet 5.5".
pub fn full_model(spec: &ModelSpec) -> String {
    let short = model(spec);
    let tool = tool(spec.provider);
    if short.starts_with(tool) {
        short
    } else {
        format!("{tool} {short}")
    }
}

/// An agent's internal name (`chief`, `lead:web`, `worker:15`) for reading.
pub fn agent(name: &str) -> String {
    if name == "chief" {
        "Orchestrator".to_owned()
    } else if let Some(repo) = name.strip_prefix("lead:") {
        format!("{repo} team lead")
    } else if let Some(number) = name.strip_prefix("worker:") {
        format!("Worker {number}")
    } else {
        name.to_owned()
    }
}

fn capital(word: &str) -> String {
    let mut letters = word.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_names_read_as_words() {
        let spec = |raw| ModelSpec::parse(raw).unwrap();
        let short = |raw| model(&spec(raw));
        assert_eq!(short("claude:sonnet"), "Sonnet 5.5");
        assert_eq!(short("claude:claude-opus-5-5"), "Opus 5.5");
        assert_eq!(short("claude:claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(short("claude:something-new"), "something-new");
        assert_eq!(short("codex"), "Codex");
        assert_eq!(short("codex:gpt-5.1"), "GPT-5.1");
        assert_eq!(short("gemini:pro"), "Gemini Pro");
        assert_eq!(full_model(&spec("claude:fable")), "Claude Fable 5.2");
        assert_eq!(full_model(&spec("gemini:flash")), "Gemini Flash");
        assert_eq!(full_model(&spec("codex")), "Codex");
        assert_eq!(agent("chief"), "Orchestrator");
        assert_eq!(agent("lead:web"), "web team lead");
        assert_eq!(agent("worker:15"), "Worker 15");
    }

    #[test]
    fn unusual_names_fall_back_to_what_was_typed() {
        let spec = |raw| model(&ModelSpec::parse(raw).unwrap());
        assert_eq!(spec("claude:claude-3-5-sonnet-20241022"), "Sonnet 3.5");
        assert_eq!(spec("claude:claude-"), "claude-");
        // No model id: the tool alone.
        assert_eq!(spec("claude:"), "Claude");
        assert_eq!(spec("gemini:2.5-pro"), "2.5-pro");
        // An agent name the glossary does not know stays as it is.
        assert_eq!(agent("reviewer:3"), "reviewer:3");
        assert_eq!(agent(""), "");
    }
}
