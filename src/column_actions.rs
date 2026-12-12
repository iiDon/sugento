//! The orchestrator's changes to the columns: set them all, add, rename,
//! move and remove. A refused change says why.

use serde::{Deserialize, Serialize};

use crate::model::{AgentId, BoardColumn, Kind, Project, Suggested};

/// Most columns a board may have, not counting the one for merged work.
const MAX: usize = 8;
const NAME: usize = 24;
const MEANING: usize = 90;
const WHY: usize = 200;
/// Unanswered suggestions one lead may have.
const OPEN: usize = 2;
/// Suggestions remembered.
const KEPT: usize = 32;
/// Invalid first sets after which the app makes the columns itself.
const TRIES: u8 = 2;

/// A column as the orchestrator writes it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Spec {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub meaning: String,
    /// needs-user, working, review or done.
    #[serde(default)]
    pub kind: String,
}

/// The four kinds the orchestrator knows, by their words.
const KINDS: [(&str, Kind); 4] = [
    ("needs-user", Kind::NeedsYou),
    ("working", Kind::Working),
    ("review", Kind::InReview),
    ("done", Kind::Ready),
];

fn kind_word(kind: Kind) -> &'static str {
    KINDS
        .iter()
        .find(|(_, k)| *k == kind)
        .map_or("done", |(word, _)| word)
}

/// The columns the orchestrator may change: all but the one for merged work,
/// which is the app's.
fn own(project: &Project) -> impl Iterator<Item = &BoardColumn> {
    project.columns.iter().filter(|c| c.kind != Kind::Shipped)
}

/// Refuses words only the app's insides use. `plain` is for a user who does
/// not write code, who must not read "PR".
fn check_known(name: &str, used: &str, plain: bool) -> Result<(), String> {
    let internal: &[&str] = if plain {
        &[
            "worker", "workers", "lead", "leads", "pr", "prs", "mr", "merge", "ci", "commit",
            "branch",
        ]
    } else {
        &["worker", "workers", "lead", "leads"]
    };
    if let Some(word) = used
        .split(|c: char| !c.is_alphanumeric())
        .find(|word| internal.contains(&word.to_lowercase().as_str()))
    {
        return Err(format!(
            "`{name}`: the user does not know the word `{word}`; say it in their words."
        ));
    }
    Ok(())
}

fn check_name(name: &str, plain: bool) -> Result<(), String> {
    let words = name.split_whitespace().count();
    if words == 0 || words > 3 {
        return Err(format!("the name `{name}` must be 1 to 3 words."));
    }
    if name.chars().count() > NAME {
        return Err(format!(
            "the name `{name}` is longer than {NAME} characters."
        ));
    }
    check_known(name, name, plain)
}

/// Checks a column's name and meaning.
fn check_words(name: &str, meaning: &str, plain: bool) -> Result<(), String> {
    check_name(name, plain)?;
    if meaning.is_empty() {
        return Err(format!(
            "`{name}` needs a `meaning`: one line saying who acts next and what makes a card leave."
        ));
    }
    if meaning.chars().count() >= MEANING {
        return Err(format!(
            "the meaning of `{name}` must be under {MEANING} characters."
        ));
    }
    check_known(name, meaning, plain)
}

/// A checked column from what the orchestrator wrote.
fn read(spec: &Spec, plain: bool) -> Result<(String, String, Kind), String> {
    let (name, meaning) = (spec.name.trim(), spec.meaning.trim());
    check_words(name, meaning, plain)?;
    let wanted = spec.kind.trim().to_lowercase().replace('_', "-");
    let Some((_, kind)) = KINDS.iter().find(|(word, _)| *word == wanted) else {
        return Err(format!(
            "`{name}` has the kind `{}`; use needs-user, working, review or done.",
            spec.kind
        ));
    };
    Ok((name.to_owned(), meaning.to_owned(), *kind))
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// The place of a column the orchestrator may change, found by its name.
fn find(project: &Project, name: &str) -> Result<usize, String> {
    project
        .columns
        .iter()
        .position(|c| c.kind != Kind::Shipped && same_name(&c.name, name))
        .ok_or_else(|| {
            let names: Vec<&str> = own(project).map(|c| c.name.as_str()).collect();
            format!(
                "there is no column `{name}`. The columns are: {}.",
                names.join(", ")
            )
        })
}

/// Takes back what cards say about columns that are gone. An ended card
/// stays ended; it rests in the column for merged work.
fn forget_dropped(project: &mut Project) {
    let ids: Vec<u64> = project.columns.iter().map(|c| c.id).collect();
    let rest = project.column_of(Kind::Shipped).map_or(0, |c| c.id);
    for card in &mut project.cards {
        if card
            .marks
            .placed
            .is_some_and(|at| !ids.contains(&at.column))
        {
            card.marks.placed = None;
        }
        if let Some(ended) = &mut card.marks.ended
            && !ids.contains(&ended.column)
        {
            ended.column = rest;
        }
    }
}

fn column(id: u64, name: String, meaning: String, kind: Kind) -> BoardColumn {
    BoardColumn {
        id,
        name,
        meaning,
        kind,
        shown: true,
        folded: None,
        by_user: false,
    }
}

/// Replaces the columns with this list, in this order. A column that keeps
/// its name and kind stays the same column, with its cards.
fn replace(project: &mut Project, list: Vec<(String, String, Kind)>) {
    project.remember_column_ids();
    let old = std::mem::take(&mut project.columns);
    for (name, meaning, kind) in list {
        let kept = old
            .iter()
            .find(|c| c.kind == kind && same_name(&c.name, &name));
        project.columns.push(match kept {
            Some(kept) => BoardColumn {
                name,
                meaning,
                ..kept.clone()
            },
            None => {
                // `columns` is not whole here, so the counter alone decides.
                project.last_column_id += 1;
                column(project.last_column_id, name, meaning, kind)
            }
        });
    }
    project
        .columns
        .extend(old.into_iter().filter(|c| c.kind == Kind::Shipped));
    // Adds the column for merged work to a board that had none.
    project.ensure_columns();
    forget_dropped(project);
}

/// Refuses a set that would undo what the user did by hand.
fn keeps_hand_changes(project: &Project, list: &[(String, String, Kind)]) -> Result<(), String> {
    let listed = |c: &BoardColumn| {
        list.iter()
            .position(|(name, _, kind)| *kind == c.kind && same_name(name, &c.name))
    };
    if let Some(lost) = own(project).find(|c| c.by_user && listed(c).is_none()) {
        return Err(format!(
            "the user changed `{}` by hand, and their change wins: keep it in the set with the kind `{}`. If the user asks for another change, use `rename_column` or `remove_column`.",
            lost.name,
            kind_word(lost.kind)
        ));
    }
    let kept: Vec<(&str, usize)> = own(project)
        .filter_map(|c| listed(c).map(|at| (c.name.as_str(), at)))
        .collect();
    if project.user_order && !kept.is_sorted_by_key(|(_, at)| *at) {
        let names: Vec<&str> = kept.iter().map(|(name, _)| *name).collect();
        return Err(format!(
            "the user ordered the columns by hand, and their change wins: keep this order: {}.",
            names.join(", ")
        ));
    }
    Ok(())
}

/// `set_columns`: the whole list at once.
pub fn set(project: &mut Project, specs: &[Spec], plain: bool) -> Result<(), String> {
    if specs.len() > MAX {
        return Err(format!(
            "at most {MAX} columns, and this set has {}.",
            specs.len()
        ));
    }
    let mut list: Vec<(String, String, Kind)> = Vec::new();
    for spec in specs {
        let (name, meaning, kind) = read(spec, plain)?;
        if list.iter().any(|(other, ..)| same_name(other, &name)) {
            return Err(format!("two columns are called `{name}`."));
        }
        list.push((name, meaning, kind));
    }
    // The column for merged work stays beside the set, so its name is taken.
    let merged = project
        .column_of(Kind::Shipped)
        .map_or(Kind::Shipped.title(), |c| c.name.as_str());
    if list.iter().any(|(name, ..)| same_name(name, merged)) {
        return Err(format!("there is already a column called `{merged}`."));
    }
    if let Some((word, _)) = KINDS
        .iter()
        .find(|(_, kind)| !list.iter().any(|(.., k)| k == kind))
    {
        return Err(format!(
            "no column has the kind `{word}`; there must be at least one of each kind."
        ));
    }
    keeps_hand_changes(project, &list)?;
    replace(project, list);
    project.bad_column_sets = 0;
    Ok(())
}

/// One plain column per kind, so work is never blocked.
pub fn fallback(project: &mut Project) {
    let list = [
        ("Needs you", Kind::NeedsYou),
        ("Working", Kind::Working),
        ("Review", Kind::InReview),
        ("Done", Kind::Ready),
    ]
    .map(|(name, kind)| (name.to_owned(), kind.hint().to_owned(), kind));
    replace(project, list.to_vec());
    project.bad_column_sets = 0;
}

/// Notes a refused `set_columns` on a board that has none yet. After the
/// second one the app makes the columns, and this says so.
pub fn refused_set(project: &mut Project) -> Option<&'static str> {
    if !project.columns.is_empty() {
        return None;
    }
    project.bad_column_sets += 1;
    if project.bad_column_sets < TRIES {
        return None;
    }
    fallback(project);
    Some(
        "The app made the columns Needs you, Working, Review and Done so work can go on. Rename them to fit this project with `rename_column`.",
    )
}

/// The place after the column `after`, or `otherwise` when none is named.
fn place(project: &Project, after: Option<&str>, otherwise: usize) -> Result<usize, String> {
    match after.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => Ok(find(project, name)? + 1),
        None => Ok(otherwise),
    }
}

fn taken(project: &Project, name: &str, except: Option<usize>) -> Result<(), String> {
    let used = project
        .columns
        .iter()
        .enumerate()
        .any(|(at, c)| Some(at) != except && same_name(&c.name, name));
    if used {
        return Err(format!("there is already a column called `{name}`."));
    }
    Ok(())
}

/// `add_column`: after the column named, or at the end.
pub fn add(
    project: &mut Project,
    spec: &Spec,
    after: Option<&str>,
    plain: bool,
) -> Result<(), String> {
    if project.columns.is_empty() {
        return Err("the board has no columns yet; use `set_columns` first.".to_owned());
    }
    if own(project).count() >= MAX {
        return Err(format!("the board already has {MAX} columns."));
    }
    let (name, meaning, kind) = read(spec, plain)?;
    taken(project, &name, None)?;
    let end = project
        .columns
        .iter()
        .position(|c| c.kind == Kind::Shipped)
        .unwrap_or(project.columns.len());
    let at = place(project, after, end)?;
    let id = project.new_column_id();
    project.columns.insert(at, column(id, name, meaning, kind));
    Ok(())
}

/// `rename_column`: a new name, and a new meaning if one is given.
pub fn rename(
    project: &mut Project,
    old: &str,
    name: &str,
    meaning: Option<&str>,
    plain: bool,
) -> Result<(), String> {
    let at = find(project, old)?;
    let name = name.trim();
    let meaning = meaning
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(&project.columns[at].meaning)
        .to_owned();
    check_words(name, &meaning, plain)?;
    taken(project, name, Some(at))?;
    project.columns[at].name = name.to_owned();
    project.columns[at].meaning = meaning;
    Ok(())
}

/// `move_column`: after the column named, or to the front.
pub fn move_to(project: &mut Project, name: &str, after: Option<&str>) -> Result<(), String> {
    let from = find(project, name)?;
    let mut to = place(project, after, 0)?;
    if to > from {
        to -= 1;
    }
    let moved = project.columns.remove(from);
    project.columns.insert(to, moved);
    Ok(())
}

/// `remove_column`: its cards move to another column of the same kind. None
/// are deleted.
pub fn remove(project: &mut Project, name: &str) -> Result<(), String> {
    let at = find(project, name)?;
    remove_at(project, at)
}

/// Removes the column at this place, for the user's Remove button too.
pub fn remove_at(project: &mut Project, at: usize) -> Result<(), String> {
    let Some(column) = project.columns.get(at) else {
        return Err("there is no such column.".to_owned());
    };
    let (kind, name) = (column.kind, column.name.clone());
    if kind == Kind::Shipped {
        return Err("the column for merged work stays.".to_owned());
    }
    if own(project).filter(|c| c.kind == kind).count() < 2 {
        return Err(format!(
            "`{name}` is the last column of the kind `{}`; add another one first.",
            kind_word(kind)
        ));
    }
    project.remember_column_ids();
    project.columns.remove(at);
    forget_dropped(project);
    Ok(())
}

/// The user's own "add column": one with a plain name, to be renamed.
pub fn add_by_hand(project: &mut Project, kind: Kind) -> Result<(), String> {
    if own(project).count() >= MAX {
        return Err(format!("the board already has {MAX} columns."));
    }
    let mut name = "New column".to_owned();
    for number in 2.. {
        if taken(project, &name, None).is_ok() {
            break;
        }
        name = format!("New column {number}");
    }
    let end = project
        .columns
        .iter()
        .position(|c| c.kind == Kind::Shipped)
        .unwrap_or(project.columns.len());
    let id = project.new_column_id();
    let meaning = kind.hint().to_owned();
    let added = BoardColumn {
        by_user: true,
        ..column(id, name, meaning, kind)
    };
    project.columns.insert(end, added);
    // A board that had no columns gets the rest it needs.
    project.ensure_columns();
    Ok(())
}

/// The user's own rename, with the same checks as the orchestrator's.
pub fn rename_by_hand(
    project: &mut Project,
    at: usize,
    name: &str,
    plain: bool,
) -> Result<(), String> {
    let name = name.trim();
    let Some(column) = project.columns.get(at) else {
        return Err("there is no such column.".to_owned());
    };
    if column.name == name {
        return Ok(());
    }
    check_name(name, plain)?;
    taken(project, name, Some(at))?;
    project.columns[at].name = name.to_owned();
    project.columns[at].by_user = true;
    Ok(())
}

/// The user's up and down. The column for merged work stays where it is, and
/// the others step over it.
pub fn move_by_hand(project: &mut Project, at: usize, step: i32) {
    let mine = |c: &BoardColumn| c.kind != Kind::Shipped;
    let columns = &project.columns;
    if !columns.get(at).is_some_and(mine) {
        return;
    }
    let other = if step < 0 {
        columns[..at].iter().rposition(mine)
    } else {
        columns[at + 1..]
            .iter()
            .position(mine)
            .map(|next| at + 1 + next)
    };
    if let Some(other) = other {
        project.columns.swap(at, other);
        project.user_order = true;
    }
}

/// The user shows or hides a column. The board always keeps one, and the
/// column for merged work is the app's.
pub fn toggle_by_hand(project: &mut Project, at: usize) {
    let others = project
        .columns
        .iter()
        .enumerate()
        .any(|(other, c)| other != at && c.shown);
    if let Some(column) = project.columns.get_mut(at)
        && column.kind != Kind::Shipped
        && (others || !column.shown)
    {
        column.shown = !column.shown;
        column.by_user = true;
    }
}

/// Tells the orchestrator that the user changed the columns by hand, with its
/// next message, and the leads too.
pub fn changed_by_user(project: &mut Project) {
    const START: &str = "[from system] The user changed the board's columns by hand";
    let names: Vec<String> = own(project)
        .map(|c| {
            let hidden = if c.shown { "" } else { ", hidden" };
            format!("{} ({}{hidden})", c.name, kind_word(c.kind))
        })
        .collect();
    let note = format!(
        "{START}, and their change wins: do not undo it. Now: {}.",
        names.join(", ")
    );
    if let Some(chief) = project.chief().map(|a| a.id)
        && let Some(agent) = project.agent_mut(chief)
    {
        agent.notes.retain(|n| !n.starts_with(START));
        agent.notes.push(note);
    }
    tell_leads(project);
}

/// The user's "back to the standard columns". Cards forget the columns that
/// go, and no old id comes back.
pub fn reset(project: &mut Project) {
    let list = crate::model::default_columns()
        .into_iter()
        .filter(|c| c.kind != Kind::Shipped)
        .map(|c| (c.name, c.meaning, c.kind))
        .collect();
    replace(project, list);
    // The standard board has nothing of the user's left on it.
    project.user_order = false;
    for column in &mut project.columns {
        column.shown = column.kind != Kind::Shipped;
        column.by_user = false;
    }
}

/// `suggest_column`: a lead's idea as mail for the orchestrator. The same
/// name is taken once, and a lead waits for an answer after `OPEN` ideas.
pub fn suggest(
    project: &mut Project,
    lead: AgentId,
    spec: &Spec,
    why: &str,
    plain: bool,
) -> Result<String, String> {
    let (name, meaning, kind) = read(spec, plain)?;
    let why = why.trim();
    if why.is_empty() || why.chars().count() >= WHY {
        return Err(format!(
            "a suggestion needs a `why` under {WHY} characters."
        ));
    }
    taken(project, &name, None)?;
    // A name that became a column may be suggested again once it is gone.
    let columns = &project.columns;
    project
        .suggested
        .retain(|s| !columns.iter().any(|c| same_name(&c.name, &s.name)));
    if project.suggested.iter().any(|s| same_name(&s.name, &name)) {
        return Err(format!("`{name}` was suggested before."));
    }
    let open = project
        .suggested
        .iter()
        .filter(|s| s.lead == lead && !s.answered)
        .count();
    if open >= OPEN {
        return Err(format!(
            "you have {OPEN} suggestions without an answer; wait for the orchestrator."
        ));
    }
    let mail = format!(
        "I suggest a column `{name}` (kind: {}): {meaning} Why: {why} Add it with `add_column`, or answer me with a short no and the reason.",
        kind_word(kind)
    );
    project.suggested.push(Suggested {
        lead,
        name,
        answered: false,
    });
    if project.suggested.len() > KEPT {
        project.suggested.remove(0);
    }
    Ok(mail)
}

/// The orchestrator wrote to this lead: its open suggestions are answered.
pub fn answered(project: &mut Project, lead: AgentId) {
    for suggested in &mut project.suggested {
        suggested.answered |= suggested.lead == lead;
    }
}

/// Tells the team leads what the columns are now, with their next message:
/// it is not worth a turn of its own.
pub fn tell_leads(project: &mut Project) {
    const START: &str = "[from system] The board's columns are now";
    let names: Vec<String> = own(project)
        .map(|c| format!("{} ({})", c.name, kind_word(c.kind)))
        .collect();
    let note = format!("{START}: {}.", names.join(", "));
    for agent in &mut project.agents {
        if matches!(agent.role, crate::model::Role::Lead { .. }) {
            // Only the newest list matters.
            agent.notes.retain(|n| !n.starts_with(START));
            agent.notes.push(note.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, kind: &str) -> Spec {
        Spec {
            name: name.to_owned(),
            meaning: "An agent is on it.".to_owned(),
            kind: kind.to_owned(),
        }
    }

    fn four() -> Vec<Spec> {
        vec![
            spec("Writing code", "working"),
            spec("Being tested", "review"),
            spec("Waiting for you", "needs-user"),
            spec("Ready to merge", "done"),
        ]
    }

    /// A project with no columns yet.
    fn empty() -> Project {
        let mut project = crate::demo::state().projects.remove(0);
        project.columns.clear();
        project
    }

    fn names(project: &Project) -> Vec<&str> {
        own(project).map(|c| c.name.as_str()).collect()
    }

    fn set_up() -> Project {
        let mut project = empty();
        set(&mut project, &four(), false).unwrap();
        project
    }

    #[test]
    fn a_set_keeps_its_order_and_adds_the_merged_column() {
        let project = set_up();
        assert_eq!(
            names(&project),
            [
                "Writing code",
                "Being tested",
                "Waiting for you",
                "Ready to merge"
            ]
        );
        assert_eq!(project.columns.len(), 5);
        assert!(!project.columns[4].shown);
    }

    #[test]
    fn a_new_set_keeps_the_columns_that_stay() {
        let mut project = set_up();
        let id = project.columns[0].id;
        let mut next = four();
        next.reverse();
        next.push(spec("Releasing", "done"));
        set(&mut project, &next, false).unwrap();
        assert_eq!(
            project.column_of(Kind::Working).map(|c| c.id),
            Some(id),
            "same name and kind is the same column"
        );
        assert_eq!(project.columns.len(), 6);
    }

    #[test]
    fn a_set_must_cover_the_four_kinds() {
        for (at, word) in [
            (0, "working"),
            (1, "review"),
            (2, "needs-user"),
            (3, "done"),
        ] {
            let mut specs = four();
            specs.remove(at);
            let why = set(&mut empty(), &specs, false).unwrap_err();
            assert!(why.contains(&format!("`{word}`")), "{why}");
        }
    }

    #[test]
    fn a_set_has_at_most_eight_and_no_two_alike() {
        let mut specs = four();
        specs.extend(["A", "B", "C", "D"].map(|n| spec(n, "working")));
        assert!(set(&mut empty(), &specs, false).is_ok());
        specs.push(spec("E", "working"));
        assert!(set(&mut empty(), &specs, false).is_err());
        let mut specs = four();
        specs.push(spec("writing CODE", "working"));
        assert!(set(&mut empty(), &specs, false).is_err());
    }

    #[test]
    fn names_and_meanings_are_checked() {
        let bad = |name: &str, meaning: &str, plain| check_words(name, meaning, plain).is_err();
        assert!(bad("", "x", false));
        assert!(bad("one two three four", "x", false));
        assert!(bad("abcdefghijklmnopqrstuvwxy", "x", false));
        assert!(!bad("abcdefghijklmnopqrstuvwx", "x", false));
        assert!(bad("Testing", "", false));
        assert!(bad("Testing", &"x".repeat(90), false));
        assert!(!bad("Testing", &"x".repeat(89), false));
        assert!(bad("Worker busy", "x", false));
        assert!(bad("Testing", "The lead checks it.", false));
        assert!(!bad(
            "Testing",
            "Leaves when a PR is opened, please.",
            false
        ));
        assert!(bad("Testing", "Leaves when a PR is opened.", true));
        assert!(read(&spec("Testing", "later"), false).is_err());
    }

    #[test]
    fn two_bad_sets_make_the_plain_columns() {
        let mut project = empty();
        assert_eq!(refused_set(&mut project), None);
        assert!(project.columns.is_empty());
        assert!(refused_set(&mut project).is_some());
        assert_eq!(names(&project), ["Needs you", "Working", "Review", "Done"]);
        // A board that has columns never falls back.
        assert_eq!(refused_set(&mut project), None);
        assert_eq!(project.bad_column_sets, 0);
    }

    #[test]
    fn add_goes_after_the_named_column_or_last() {
        let mut project = set_up();
        add(
            &mut project,
            &spec("Testing", "working"),
            Some("writing code"),
            false,
        )
        .unwrap();
        add(&mut project, &spec("Releasing", "done"), None, false).unwrap();
        assert_eq!(
            names(&project),
            [
                "Writing code",
                "Testing",
                "Being tested",
                "Waiting for you",
                "Ready to merge",
                "Releasing"
            ]
        );
        assert_eq!(project.columns.last().map(|c| c.kind), Some(Kind::Shipped));
        assert!(add(&mut project, &spec("Testing", "working"), None, false).is_err());
        assert!(add(&mut project, &spec("X", "working"), Some("Nowhere"), false).is_err());
        for name in ["G", "H"] {
            add(&mut project, &spec(name, "working"), None, false).unwrap();
        }
        assert!(add(&mut project, &spec("I", "working"), None, false).is_err());
        assert!(add(&mut empty(), &spec("Testing", "working"), None, false).is_err());
    }

    #[test]
    fn rename_checks_the_new_name() {
        let mut project = set_up();
        rename(&mut project, "Writing code", "Being built", None, false).unwrap();
        assert_eq!(names(&project)[0], "Being built");
        assert_eq!(project.columns[0].meaning, "An agent is on it.");
        assert!(rename(&mut project, "Being built", "being tested", None, false).is_err());
        assert!(rename(&mut project, "Shipped", "Live", None, false).is_err());
        rename(
            &mut project,
            "Being built",
            "Being Built",
            Some("New."),
            false,
        )
        .unwrap();
        assert_eq!(project.columns[0].meaning, "New.");
    }

    #[test]
    fn move_puts_a_column_after_another_or_first() {
        let mut project = set_up();
        move_to(&mut project, "Ready to merge", None).unwrap();
        move_to(&mut project, "Ready to merge", Some("Being tested")).unwrap();
        assert_eq!(
            names(&project),
            [
                "Writing code",
                "Being tested",
                "Ready to merge",
                "Waiting for you"
            ]
        );
        assert!(move_to(&mut project, "Nope", None).is_err());
    }

    #[test]
    fn removing_a_column_keeps_its_cards_and_one_of_each_kind() {
        let mut project = set_up();
        assert!(remove(&mut project, "Writing code").is_err());
        add(&mut project, &spec("Testing", "working"), None, false).unwrap();
        let testing = project.columns[find(&project, "Testing").unwrap()].id;
        let cards = project.cards.len();
        project.cards[0].kind = Kind::Working;
        project.cards[0].marks.placed = Some(crate::card_tools::Placed {
            column: testing,
            over: Kind::Working,
        });
        remove(&mut project, "Testing").unwrap();
        assert_eq!(project.cards.len(), cards);
        assert_eq!(project.cards[0].marks.placed, None);
        assert_eq!(
            project
                .column_for(&project.cards[0])
                .map(|c| c.name.as_str()),
            Some("Writing code")
        );
    }

    #[test]
    fn the_user_adds_and_removes_and_the_orchestrator_hears() {
        let mut project = set_up();
        add_by_hand(&mut project, Kind::Working).unwrap();
        add_by_hand(&mut project, Kind::Working).unwrap();
        assert!(names(&project).contains(&"New column 2"));
        let at = find(&project, "New column").unwrap();
        remove_at(&mut project, at).unwrap();
        let shipped = project.columns.len() - 1;
        assert!(remove_at(&mut project, shipped).is_err());
        changed_by_user(&mut project);
        changed_by_user(&mut project);
        let notes = &project.chief().unwrap().notes;
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("their change wins") && notes[0].contains("New column 2"));
        for _ in 0..8 {
            let _ = add_by_hand(&mut project, Kind::Ready);
        }
        assert_eq!(own(&project).count(), MAX);
    }

    #[test]
    fn going_back_to_the_standard_columns_reuses_no_id() {
        let mut project = set_up();
        let highest = project.columns.iter().map(|c| c.id).max().unwrap();
        let gone = project.columns[0].id;
        project.cards[0].marks.placed = Some(crate::card_tools::Placed {
            column: gone,
            over: Kind::Working,
        });
        reset(&mut project);
        assert_eq!(project.cards[0].marks.placed, None);
        assert!(own(&project).all(|c| c.id > highest));
    }

    #[test]
    fn a_rename_by_hand_is_checked() {
        let mut project = set_up();
        let mut rename = |name: &str, plain| rename_by_hand(&mut project, 0, name, plain);
        assert!(rename(" ", false).is_err());
        assert!(rename("being TESTED", false).is_err());
        assert!(rename("one two three four", false).is_err());
        assert!(rename(&"x".repeat(25), false).is_err());
        assert!(rename("With a lead", false).is_err());
        assert!(rename("PR review", true).is_err());
        rename("PR review", false).unwrap();
        assert_eq!(names(&project)[0], "PR review");
        assert!(project.columns[0].by_user);
    }

    #[test]
    fn a_later_set_keeps_what_the_user_did_by_hand() {
        let mut project = set_up();
        rename_by_hand(&mut project, 0, "Building", false).unwrap();
        toggle_by_hand(&mut project, 1);
        move_by_hand(&mut project, 3, -1);
        let hidden = project.columns[1].id;

        let why = set(&mut project, &four(), false).unwrap_err();
        assert!(why.contains("`Building`"), "{why}");
        let mut list = [
            spec("Building", "working"),
            spec("Being tested", "review"),
            spec("Waiting for you", "needs-user"),
            spec("Ready to merge", "done"),
        ];
        let why = set(&mut project, &list, false).unwrap_err();
        assert!(why.contains("Ready to merge, Waiting for you"), "{why}");
        list.swap(2, 3);
        set(&mut project, &list, false).unwrap();
        let kept = project.columns.iter().find(|c| c.id == hidden).unwrap();
        assert!(!kept.shown);

        reset(&mut project);
        assert!(!project.user_order);
        assert!(project.columns.iter().all(|c| !c.by_user));
        assert!(own(&project).all(|c| c.shown));
        set(&mut project, &four(), false).unwrap();
    }

    #[test]
    fn the_merged_column_is_not_moved_or_hidden() {
        let mut project = set_up();
        let last = project.columns.len() - 1;
        project.columns[last].shown = true;
        let before = project.columns.clone();
        move_by_hand(&mut project, last, -1);
        move_by_hand(&mut project, last - 1, 1);
        toggle_by_hand(&mut project, last);
        assert_eq!(project.columns, before);
        assert!(!project.user_order);
        // Others step over it, wherever old data left it.
        project.columns.swap(0, last);
        move_by_hand(&mut project, 1, -1);
        move_by_hand(&mut project, 1, 1);
        assert_eq!(project.columns[0].kind, Kind::Shipped);
        assert!(project.user_order);
    }

    #[test]
    fn a_suggestion_says_why() {
        let mut project = set_up();
        let idea = spec("Releasing", "done");
        let mail = suggest(&mut project, 7, &idea, "Releases take an hour.", false).unwrap();
        assert!(mail.contains("`Releasing` (kind: done)") && mail.contains("take an hour"));
    }

    #[test]
    fn a_bad_or_repeated_suggestion_is_refused() {
        let mut project = set_up();
        let mut ask = |lead, spec: &Spec, why: &str| suggest(&mut project, lead, spec, why, false);
        let long = "x".repeat(200);
        assert!(ask(7, &spec("Releasing", "done"), " ").is_err());
        assert!(ask(7, &spec("Releasing", "done"), &long).is_err());
        assert!(ask(7, &spec(&long, "done"), "why").is_err());
        assert!(ask(7, &spec("Releasing", ""), "why").is_err());
        assert!(ask(7, &spec("Releasing", "later"), "why").is_err());
        assert!(ask(7, &spec("writing code", "done"), "why").is_err());
        let wordy = Spec {
            meaning: long.clone(),
            ..spec("Releasing", "done")
        };
        assert!(ask(7, &wordy, "why").is_err());

        ask(7, &spec("Releasing", "done"), "why").unwrap();
        assert!(ask(8, &spec("releasing", "done"), "why").is_err());
        ask(7, &spec("Designing", "working"), "why").unwrap();
        assert!(ask(7, &spec("Writing docs", "working"), "why").is_err());
        // Another lead has its own limit, and an answer frees this one.
        ask(8, &spec("Writing docs", "working"), "why").unwrap();
        answered(&mut project, 7);
        suggest(&mut project, 7, &spec("Measuring", "working"), "why", false).unwrap();
    }

    #[test]
    fn a_dropped_column_leaves_no_trace_and_its_id_is_not_used_again() {
        for by_set in [false, true] {
            let mut project = set_up();
            add(&mut project, &spec("Testing", "working"), None, false).unwrap();
            let gone = project.columns[find(&project, "Testing").unwrap()].id;
            project.cards[0].marks.placed = Some(crate::card_tools::Placed {
                column: gone,
                over: Kind::Working,
            });
            project.cards[1].marks.ended = Some(crate::card_tools::Ended {
                outcome: crate::card_tools::Outcome::Success,
                summary: "x".into(),
                column: gone,
                cancelled_issue: false,
            });
            if by_set {
                set(&mut project, &four(), false).unwrap();
            } else {
                remove(&mut project, "Testing").unwrap();
            }
            assert_eq!(project.cards[0].marks.placed, None);
            let merged = project.column_of(Kind::Shipped).unwrap().id;
            let ended = project.cards[1].marks.ended.as_ref().unwrap();
            assert_eq!(ended.column, merged);
            add(&mut project, &spec("Releasing", "done"), None, false).unwrap();
            let new = project.columns[find(&project, "Releasing").unwrap()].id;
            assert!(new > gone, "{new} reuses {gone}");
        }
    }

    #[test]
    fn a_set_may_not_use_the_name_of_the_merged_column() {
        let mut specs = four();
        specs[3].name = "shipped".to_owned();
        assert!(set(&mut empty(), &specs, false).is_err());
        assert!(set(&mut set_up(), &specs, false).is_err());
    }

    #[test]
    fn leads_are_told_only_the_newest_list() {
        let mut project = set_up();
        tell_leads(&mut project);
        remove(&mut project, "Writing code").unwrap_err();
        rename(&mut project, "Writing code", "Building", None, false).unwrap();
        tell_leads(&mut project);
        let lead = project.lead_of(0).unwrap();
        assert_eq!(lead.notes.len(), 1);
        assert!(lead.notes[0].contains("Building (working)"));
        assert!(project.chief().unwrap().notes.is_empty());
    }

    fn plan(names: [&str; 4]) -> Vec<Spec> {
        let kinds = ["working", "review", "needs-user", "done"];
        let mut specs: Vec<Spec> = names.iter().zip(kinds).map(|(n, k)| spec(n, k)).collect();
        specs[2].meaning = "Waiting for your answer. Leaves when you reply.".to_owned();
        specs
    }

    #[test]
    fn a_developer_set_may_use_developer_words() {
        let mut project = empty();
        let specs = plan([
            "Writing code",
            "In review",
            "Waiting for you",
            "Merging the MR",
        ]);
        specs
            .iter()
            .for_each(|s| check_words(&s.name, &s.meaning, false).unwrap());
        set(&mut project, &specs, false).unwrap();
        assert_eq!(
            names(&project),
            [
                "Writing code",
                "In review",
                "Waiting for you",
                "Merging the MR"
            ]
        );
        assert!(project.columns.iter().all(|c| !c.meaning.is_empty()));
    }

    #[test]
    fn a_not_a_coder_set_uses_everyday_words_only() {
        let mut project = empty();
        let good = plan(["Being built", "Being checked", "Waiting for you", "Live"]);
        set(&mut project, &good, true).unwrap();
        assert_eq!(
            names(&project),
            ["Being built", "Being checked", "Waiting for you", "Live"]
        );
        // The developer names and meanings are refused with the reason.
        let mut project = empty();
        let bad = plan([
            "Writing code",
            "In review",
            "Waiting for you",
            "Merging the MR",
        ]);
        let why = set(&mut project, &bad, true).unwrap_err();
        assert!(why.contains("MR"), "{why}");
        let mut with_pr = good.clone();
        with_pr[0].meaning = "Leaves when a PR is opened.".to_owned();
        assert!(
            set(&mut empty(), &with_pr, true)
                .unwrap_err()
                .contains("PR")
        );
    }

    #[test]
    fn a_not_a_coder_set_refuses_merge_ci_commit_and_branch() {
        for word in ["merge", "CI", "Commit", "branch"] {
            let mut specs = plan(["Being built", "Being checked", "Waiting for you", "Live"]);
            specs[1].meaning = format!("Leaves when the {word} is done.");
            let why = set(&mut empty(), &specs, true).unwrap_err();
            assert!(why.contains(word), "{why}");
            assert!(set(&mut empty(), &specs, false).is_ok());
        }
    }
}
