//! Repo names: the name shown in the app, and the lead's address made from it.

use std::path::Path;

use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

use crate::model::{Project, Role, Who};
use crate::setup::{self, RepoCheck};

/// The address form of a name: lower case, with no spaces and no colons.
/// Empty when the name has no letter or digit.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() || matches!(ch, '_' | '.') {
            out.push(ch);
        } else if ch.general_category_group() == GeneralCategoryGroup::Mark {
            continue;
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-');
    if out.chars().any(char::is_alphanumeric) {
        out.to_owned()
    } else {
        String::new()
    }
}

/// Says why `name` cannot be used, next to the other repos' names. Two names
/// that would give the same address count as the same name.
pub fn check<'a>(name: &str, others: impl IntoIterator<Item = &'a str>) -> Result<(), String> {
    let wanted = slug(name);
    if wanted.is_empty() {
        return Err("Give the repo a name with at least one letter or number.".to_owned());
    }
    match others.into_iter().find(|other| slug(other) == wanted) {
        Some(other) => Err(format!("Another repo is already named {other}.")),
        None => Ok(()),
    }
}

/// The name a newly added repo gets: its name on GitHub, or else the folder
/// name. A number is added if another repo has it already.
pub fn default_name<'a>(path: &Path, others: impl IntoIterator<Item = &'a str>) -> String {
    let github = match setup::inspect(&path.display().to_string()) {
        RepoCheck::Good(full) => full.rsplit('/').next().map(str::to_owned),
        _ => None,
    };
    let folder = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let base = github
        .into_iter()
        .chain(folder)
        .find(|name| !slug(name).is_empty())
        .unwrap_or_else(|| "repo".to_owned());
    let others: Vec<&str> = others.into_iter().collect();
    let mut name = base.clone();
    let mut number = 1;
    while check(&name, others.iter().copied()).is_err() {
        number += 1;
        name = format!("{base}-{number}");
    }
    name
}

/// Renames one repo. Its lead's address changes with it, also in the chats
/// and in mail still waiting. Nothing changes when it returns an error.
/// Says whether anything changed.
pub fn rename_repo(project: &mut Project, repo: usize, name: &str) -> Result<bool, String> {
    let name = name.trim();
    let Some(current) = project.repos.get(repo).map(|r| r.name.clone()) else {
        return Ok(false);
    };
    if current == name {
        return Ok(false);
    }
    let others = project.repos.iter().enumerate();
    check(
        name,
        others
            .filter(|(index, _)| *index != repo)
            .map(|(_, r)| r.name.as_str()),
    )?;
    project.repos[repo].name = name.to_owned();

    let address = format!("lead:{}", slug(name));
    let old = project.lead_of(repo).map(|lead| lead.name.clone());
    if let Some(old) = old.as_deref().filter(|old| *old != address) {
        change_address(project, old, &address);
    }
    // Agents that are already running learned the old name; tell them.
    let mut note = format!("The repo `{current}` is now called `{name}`.");
    if let Some(old) = old.filter(|old| *old != address) {
        note = format!("{note} Its team lead's address is now `{address}` (it was `{old}`).");
    }
    for agent in project.agents.iter_mut().filter(|a| a.primed) {
        agent.notes.push(note.clone());
        if agent.role == Role::Chief {
            agent.push(Who::System, note.clone());
        }
    }
    Ok(true)
}

/// Gives the agent at `old` the address `new`, everywhere it was saved.
fn change_address(project: &mut Project, old: &str, new: &str) {
    let (from_old, from_new) = (format!("[from {old}] "), format!("[from {new}] "));
    let (quoted_old, quoted_new) = (format!("`{old}`"), format!("`{new}`"));
    let who_old = Who::From(old.to_owned());
    for agent in &mut project.agents {
        if agent.name == old {
            agent.name = new.to_owned();
        }
        for mail in &mut agent.inbox {
            if let Some(rest) = mail.strip_prefix(&from_old) {
                *mail = format!("{from_new}{rest}");
            }
        }
        for note in &mut agent.notes {
            *note = note.replace(&quoted_old, &quoted_new);
        }
        for entry in &mut agent.transcript {
            if entry.who == who_old {
                entry.who = Who::From(new.to_owned());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::State;

    /// The data of version 0.10.13: one repo `web`, a lead and a worker.
    fn old_state() -> State {
        serde_json::from_str(include_str!("testdata/state-0.10.13.json")).unwrap()
    }

    #[test]
    fn a_slug_has_no_spaces_and_no_colons() {
        assert_eq!(slug("  My Web: App  "), "my-web-app");
        assert_eq!(slug("api_v2.0"), "api_v2.0");
        assert_eq!(slug("متجر ويب"), "متجر-ويب");
        assert_eq!(slug("हिंदी"), "हिंदी");
        assert_eq!(slug("r\u{65}\u{301}sume"), "resume");
        assert_eq!(slug(" :: "), "");
        assert_eq!(slug("..."), "");
    }

    #[test]
    fn a_turkish_capital_i_keeps_its_word_whole() {
        assert_eq!(slug("İstanbul"), "istanbul");
    }

    #[test]
    fn names_must_be_filled_and_unique() {
        let others = ["web", "My API"];
        assert!(check("docs", others).is_ok());
        assert!(check("   ", others).is_err());
        assert!(check("Web", others).is_err());
        assert!(check("my-api", others).is_err());
    }

    #[test]
    fn a_new_repo_is_named_after_github_or_its_folder() {
        let root = std::env::temp_dir().join(format!("sugento-name-{}", std::process::id()));
        let github = root.join("local-copy");
        std::fs::create_dir_all(github.join(".git")).unwrap();
        let config = "url = git@github.com:acme/Web.git";
        std::fs::write(github.join(".git").join("config"), config).unwrap();
        assert_eq!(default_name(&github, []), "Web");
        assert_eq!(default_name(&github, ["web"]), "Web-2");
        assert_eq!(default_name(&root.join("My Docs"), []), "My Docs");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn renaming_moves_the_address_with_chats_and_waiting_mail() {
        let mut project = old_state().projects.remove(0);
        let (chief, lead, worker) = (
            project.agents[0].id,
            project.agents[1].id,
            project.agents[2].id,
        );
        project.deliver(chief, "lead:web", "Done, see `lead:web`.");
        project.agent_mut(lead).unwrap().session = Some("kept".to_owned());
        let cards = project.cards.len();
        let said = project.agent(worker).unwrap().transcript.len();

        assert_eq!(rename_repo(&mut project, 0, " Web Shop "), Ok(true));

        assert_eq!(project.repos[0].name, "Web Shop");
        assert_eq!(project.agent(lead).unwrap().name, "lead:web-shop");
        assert_eq!(project.resolve("lead:web-shop"), Some(lead));
        assert_eq!(project.resolve("lead:web"), None);
        let mail = project.agent(chief).unwrap().inbox.back().unwrap();
        assert_eq!(mail, "[from lead:web-shop] Done, see `lead:web`.");
        let first = &project.agent(worker).unwrap().transcript[0];
        assert_eq!(first.who, Who::From("lead:web-shop".to_owned()));
        assert_eq!(project.agent(worker).unwrap().transcript.len(), said);
        assert_eq!(
            project.agent(lead).unwrap().session.as_deref(),
            Some("kept")
        );
        assert_eq!(project.cards.len(), cards);
    }

    #[test]
    fn a_refused_name_changes_nothing() {
        let mut project = old_state().projects.remove(0);
        assert!(rename_repo(&mut project, 0, " : ").is_err());
        assert_eq!(project.repos[0].name, "web");
        assert_eq!(project.agents[1].name, "lead:web");
        assert_eq!(rename_repo(&mut project, 0, "web"), Ok(false));
    }
}
