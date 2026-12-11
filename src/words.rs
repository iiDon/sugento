//! The glossary: how internal names read on screen.
//!
//! - Orchestrator: the one agent you talk to.
//! - Team lead: runs the workers of one repo.
//! - Worker: does one task.
//! - A model reads like its product name: "Claude Sonnet".

use crate::model::ModelSpec;

/// `claude:sonnet` as "Claude Sonnet".
pub fn model(spec: &ModelSpec) -> String {
    let label = spec.label();
    let (tool, model) = label.split_once(':').unwrap_or((&label, ""));
    let mut words = capital(tool);
    if !model.is_empty() {
        words.push(' ');
        // A full model id, such as `gpt-5.1`, stays as typed.
        if model.chars().all(char::is_alphabetic) {
            words.push_str(&capital(model));
        } else {
            words.push_str(model);
        }
    }
    words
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
        let spec = |raw| model(&ModelSpec::parse(raw).unwrap());
        assert_eq!(spec("claude:sonnet"), "Claude Sonnet");
        assert_eq!(spec("codex"), "Codex");
        assert_eq!(spec("codex:gpt-5.1"), "Codex gpt-5.1");
        assert_eq!(agent("chief"), "Orchestrator");
        assert_eq!(agent("lead:web"), "web team lead");
        assert_eq!(agent("worker:15"), "Worker 15");
    }

    #[test]
    fn unusual_names_fall_back_to_what_was_typed() {
        let spec = |raw| model(&ModelSpec::parse(raw).unwrap());
        // No model id: the tool alone.
        assert_eq!(spec("claude:"), "Claude");
        assert_eq!(spec("gemini:2.5-pro"), "Gemini 2.5-pro");
        // An agent name the glossary does not know stays as it is.
        assert_eq!(agent("reviewer:3"), "reviewer:3");
        assert_eq!(agent(""), "");
    }
}
