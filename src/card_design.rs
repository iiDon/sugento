//! What an agent may put on its task card: the saved shape of a card's design
//! and the rules for changing it. Only the steps can be set so far; the other
//! parts are saved data that later versions draw.
//!
//! Reading an agent's request happens in `actions`; the functions here apply
//! it, so tools can use them too.

use serde::{Deserialize, Serialize};

use crate::actions::Action;
use crate::model::{Agent, AgentId, Card, Project, Role};
use crate::{chatlog, metrics, queue, stream};

pub const MAX_STEPS: usize = 12;
pub const MAX_WORDS: usize = 6;
pub const MAX_CHARS: usize = 80;
pub const MAX_BADGES: usize = 4;
pub const BADGE_CHARS: usize = 16;
pub const MAX_FIELDS: usize = 6;
pub const LABEL_CHARS: usize = 20;
pub const VALUE_CHARS: usize = 60;
pub const MAX_LINKS: usize = 4;
pub const LINK_CHARS: usize = 30;
pub const URL_CHARS: usize = 300;
/// A card shows a link's host whole, so it must fit one line.
pub const MAX_HOST: usize = 36;
pub const MAX_LINE_WORDS: usize = 10;
pub const MAX_NOTE_WORDS: usize = 40;
pub const MAX_NOTE_CHARS: usize = 280;
/// The longest emoji, such as a family, is far shorter than this.
const EMOJI_CHARS: usize = 16;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Design {
    pub steps: Vec<Step>,
    /// One plain line under the title.
    pub status_line: String,
    /// Percent done, 0 to 100.
    pub progress: Option<u8>,
    pub badges: Vec<Badge>,
    pub fields: Vec<Field>,
    pub links: Vec<Link>,
    /// Shown when the card is opened.
    pub note: String,
    pub emoji: String,
    #[serde(deserialize_with = "lenient_accent")]
    pub accent: Option<Accent>,
}

/// A saved accent this version does not know (for example from another
/// version) is dropped; it must never stop a project from loading.
fn lenient_accent<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<Accent>, D::Error> {
    let name = Option::<String>::deserialize(from)?;
    Ok(name.and_then(|name| Accent::parse(&name).ok()))
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub title: String,
    #[serde(default)]
    pub state: StepState,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    #[default]
    Todo,
    Doing,
    Done,
    Skipped,
    Failed,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Badge {
    pub text: String,
    #[serde(default)]
    pub tone: Tone,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    #[default]
    Info,
    Good,
    Warn,
    Bad,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub label: String,
    pub value: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub label: String,
    pub url: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Accent {
    Blue,
    Violet,
    Pink,
    Teal,
    Grey,
    Brown,
}

impl Accent {
    /// Only colours the app does not use to say how a task is going: red,
    /// orange and green are left out on purpose.
    pub const NAMES: &'static str = "blue, violet, pink, teal, grey, brown";

    pub fn parse(name: &str) -> Result<Self, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            "blue" => Ok(Self::Blue),
            "violet" => Ok(Self::Violet),
            "pink" => Ok(Self::Pink),
            "teal" => Ok(Self::Teal),
            "grey" | "gray" => Ok(Self::Grey),
            "brown" => Ok(Self::Brown),
            _ => Err(format!(
                "The accent must be one of: {}. Red, orange and green show how a task is going, so they are not allowed. Nothing changed.",
                Self::NAMES
            )),
        }
    }
}

/// Whether an action only changes the design of a card: its steps or its
/// status line.
pub fn is_step(action: &Action) -> bool {
    matches!(
        action,
        Action::SetSteps { .. }
            | Action::UpdateStep { .. }
            | Action::SetStatusLine { .. }
            | Action::SetProgress(..)
            | Action::SetNote(..)
            | Action::SetEmoji(..)
            | Action::SetAccent(..)
            | Action::SetBadges { .. }
            | Action::SetFields { .. }
            | Action::SetLinks { .. }
    )
}

/// Does a step action; any other action is left alone.
pub fn apply(project: &mut Project, from: AgentId, action: &Action) -> Result<(), String> {
    match action {
        Action::SetSteps { card, steps } => set_steps(project, from, *card, steps),
        Action::UpdateStep { card, index, state } => {
            update_step(project, from, *card, *index, *state)
        }
        Action::SetBadges { card, badges } => set_badges(project, from, *card, badges),
        Action::SetFields { card, fields } => set_fields(project, from, *card, fields),
        Action::SetLinks { card, links } => set_links(project, from, *card, links),
        Action::SetStatusLine { card, text } => set_status_line(project, from, *card, text),
        Action::SetProgress(a) => set_progress(project, from, a.card, a.percent.as_ref()),
        Action::SetNote(a) => set_note(project, from, a.card, &a.text),
        Action::SetEmoji(a) => set_emoji(project, from, a.card, &a.emoji),
        Action::SetAccent(a) => set_accent(project, from, a.card, a.accent.as_deref()),
        _ => Ok(()),
    }
}

/// One text of a card, cleaned, not empty and not longer than `max`.
fn short(what: &str, text: &str, max: usize) -> Result<String, String> {
    let text = clean(text);
    if text.is_empty() {
        return Err(format!("{what} is empty. Nothing changed."));
    }
    if text.chars().count() > max {
        return Err(format!(
            "{what} is too long: at most {max} characters. Nothing changed."
        ));
    }
    Ok(text)
}

fn too_many(what: &str, max: usize, sent: usize) -> String {
    format!("A card takes at most {max} {what}; you sent {sent}. Nothing changed.")
}

/// Replaces the badges of a card. An empty list removes them.
pub fn set_badges(
    project: &mut Project,
    from: AgentId,
    card: Option<u64>,
    badges: &[Badge],
) -> Result<(), String> {
    let card = card_for(project, from, card)?;
    if badges.len() > MAX_BADGES {
        return Err(too_many("badges", MAX_BADGES, badges.len()));
    }
    let mut clean_badges = Vec::with_capacity(badges.len());
    for (i, badge) in badges.iter().enumerate() {
        let text = short(&format!("Badge {}", i + 1), &badge.text, BADGE_CHARS)?;
        clean_badges.push(Badge {
            text,
            tone: badge.tone,
        });
    }
    card.design.badges = clean_badges;
    Ok(())
}

/// Replaces the fields of a card. An empty list removes them.
pub fn set_fields(
    project: &mut Project,
    from: AgentId,
    card: Option<u64>,
    fields: &[Field],
) -> Result<(), String> {
    let card = card_for(project, from, card)?;
    if fields.len() > MAX_FIELDS {
        return Err(too_many("fields", MAX_FIELDS, fields.len()));
    }
    let mut clean_fields = Vec::with_capacity(fields.len());
    for (i, field) in fields.iter().enumerate() {
        let n = i + 1;
        clean_fields.push(Field {
            label: short(&format!("Label of field {n}"), &field.label, LABEL_CHARS)?,
            value: short(&format!("Value of field {n}"), &field.value, VALUE_CHARS)?,
        });
    }
    card.design.fields = clean_fields;
    Ok(())
}

/// Replaces the links of a card. Only https addresses are kept.
pub fn set_links(
    project: &mut Project,
    from: AgentId,
    card: Option<u64>,
    links: &[Link],
) -> Result<(), String> {
    let card = card_for(project, from, card)?;
    if links.len() > MAX_LINKS {
        return Err(too_many("links", MAX_LINKS, links.len()));
    }
    let mut clean_links = Vec::with_capacity(links.len());
    for (i, link) in links.iter().enumerate() {
        let n = i + 1;
        let label = short(&format!("Label of link {n}"), &link.label, LINK_CHARS)?;
        let url = https_url(&link.url)
            .ok_or_else(|| format!("Link {n} is not a plain https address. Nothing changed."))?;
        clean_links.push(Link { label, url });
    }
    card.design.links = clean_links;
    Ok(())
}

/// The address when it is a plain `https://host[:port]/...` one. The host is
/// letters, digits, dots and hyphens (punycode for other scripts; at most
/// `MAX_HOST` characters); the rest
/// holds only unreserved and percent-encoded characters and `/ ? # = & - _ . ~ : + ,`.
/// No spaces, quotes, `^ | < > ` $ ( ) ;`, control characters or user name.
pub fn https_url(text: &str) -> Option<String> {
    let url = text.trim();
    let rest = url.strip_prefix("https://")?;
    if url.chars().count() > URL_CHARS {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let host_ok = host.len() <= MAX_HOST
        && host.contains('.')
        && host.split('.').all(|part| {
            !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    let port_ok = port.is_none_or(|p| {
        !p.is_empty()
            && p.len() <= 5
            && p.chars().all(|c| c.is_ascii_digit())
            && p.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n))
    });
    let mut chars = tail.chars().peekable();
    let mut tail_ok = true;
    while let Some(c) = chars.next() {
        tail_ok &= match c {
            '%' => {
                let hex = |c: Option<char>| c.is_some_and(|c| c.is_ascii_hexdigit());
                hex(chars.next()) && hex(chars.next())
            }
            c => c.is_ascii_alphanumeric() || "/?#=&-_.~:+,".contains(c),
        };
    }
    (host_ok && port_ok && tail_ok).then(|| url.to_owned())
}

/// The host of an https address, which a card shows next to the label so the
/// label cannot hide where a click goes.
pub fn link_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    // A port is allowed; show the name without it.
    let name = rest[..end].split(':').next().unwrap_or_default();
    (!name.is_empty()).then(|| name.to_ascii_lowercase())
}

/// Sets the plain line under a card's title. Empty text clears it.
pub fn set_status_line(
    project: &mut Project,
    from: AgentId,
    card: Option<u64>,
    text: &str,
) -> Result<(), String> {
    let card = card_for(project, from, card)?;
    let text = clean(text);
    if text.chars().count() > MAX_CHARS || text.split_whitespace().count() > MAX_LINE_WORDS {
        return Err(format!(
            "The status line is too long: at most {MAX_LINE_WORDS} words and {MAX_CHARS} characters. Nothing changed."
        ));
    }
    card.design.status_line = text;
    Ok(())
}

/// Sets the percent done of a card. `None` (written as `null`) clears the bar.
pub fn set_progress(
    project: &mut Project,
    from: AgentId,
    card: Option<u64>,
    percent: Option<&serde_json::Value>,
) -> Result<(), String> {
    let card = card_for(project, from, card)?;
    let percent = match percent {
        None => None,
        Some(sent) => Some(
            sent.as_i64()
                .and_then(|n| u8::try_from(n).ok())
                .filter(|n| *n <= 100)
                .ok_or_else(|| {
                    format!(
                        "Progress is a whole number from 0 to 100; you sent {sent}. Nothing changed."
                    )
                })?,
        ),
    };
    card.design.progress = percent;
    Ok(())
}

/// Sets the note shown when a card is opened. Empty text clears it.
pub fn set_note(
    project: &mut Project,
    from: AgentId,
    card: Option<u64>,
    text: &str,
) -> Result<(), String> {
    let card = card_for(project, from, card)?;
    let text = clean(text);
    if text.chars().count() > MAX_NOTE_CHARS || text.split_whitespace().count() > MAX_NOTE_WORDS {
        return Err(format!(
            "The note is too long: at most {MAX_NOTE_WORDS} words and {MAX_NOTE_CHARS} characters. Nothing changed."
        ));
    }
    card.design.note = text;
    Ok(())
}

/// Sets the one emoji before a card's title. Empty text clears it.
pub fn set_emoji(
    project: &mut Project,
    from: AgentId,
    card: Option<u64>,
    emoji: &str,
) -> Result<(), String> {
    let card = card_for(project, from, card)?;
    if !emoji.is_empty() && !is_one_emoji(emoji) {
        return Err(
            "The emoji must be exactly one emoji and nothing else. Nothing changed.".into(),
        );
    }
    card.design.emoji = emoji.to_owned();
    Ok(())
}

/// Sets the accent colour of a card. `None` clears it.
pub fn set_accent(
    project: &mut Project,
    from: AgentId,
    card: Option<u64>,
    accent: Option<&str>,
) -> Result<(), String> {
    let card = card_for(project, from, card)?;
    card.design.accent = accent.map(Accent::parse).transpose()?;
    Ok(())
}

/// Whether the text is exactly one emoji, by the Unicode list: a picture, a
/// flag, a keycap or a joined sequence. Other symbols are not.
pub fn is_one_emoji(text: &str) -> bool {
    if text.is_empty() || text.chars().count() > EMOJI_CHARS {
        return false;
    }
    // A picture written without its picture mark is still that picture.
    emojis::get(text).is_some()
        || (!text.is_ascii() && emojis::get(&format!("{text}\u{FE0F}")).is_some())
}

/// Replaces the steps of a card. An empty list removes them.
pub fn set_steps(
    project: &mut Project,
    from: AgentId,
    card: Option<u64>,
    steps: &[Step],
) -> Result<(), String> {
    let card = card_for(project, from, card)?;
    if steps.len() > MAX_STEPS {
        return Err(format!(
            "A card takes at most {MAX_STEPS} steps; you sent {}. Nothing changed.",
            steps.len()
        ));
    }
    let mut clean_steps = Vec::with_capacity(steps.len());
    for (index, step) in steps.iter().enumerate() {
        let title = clean(&step.title);
        let number = index + 1;
        if title.is_empty() {
            return Err(format!("Step {number} has no title. Nothing changed."));
        }
        if title.chars().count() > MAX_CHARS || title.split(' ').count() > MAX_WORDS {
            return Err(format!(
                "Step {number} is too long: at most {MAX_WORDS} words and {MAX_CHARS} characters. Nothing changed."
            ));
        }
        clean_steps.push(Step {
            title,
            state: step.state,
        });
    }
    card.design.steps = clean_steps;
    Ok(())
}

/// Changes the state of one step. Steps are counted from 1.
pub fn update_step(
    project: &mut Project,
    from: AgentId,
    card: Option<u64>,
    index: usize,
    state: StepState,
) -> Result<(), String> {
    let card = card_for(project, from, card)?;
    let count = card.design.steps.len();
    let id = card.id;
    let step = index
        .checked_sub(1)
        .and_then(|i| card.design.steps.get_mut(i))
        .ok_or_else(|| {
            format!("Card {id} has no step {index}: it has {count} steps, counted from 1.")
        })?;
    step.state = state;
    Ok(())
}

/// The line a card shows for its steps: the one being done, else the one
/// that failed, else the next one.
pub fn current(steps: &[Step]) -> String {
    let count = steps.len();
    let at = |state| steps.iter().position(|s| s.state == state);
    let found = at(StepState::Doing)
        .or_else(|| at(StepState::Failed))
        .or_else(|| at(StepState::Todo));
    let Some(index) = found else {
        return format!("All {count} steps finished");
    };
    let step = &steps[index];
    let failed = if step.state == StepState::Failed {
        " failed"
    } else {
        ""
    };
    format!("Step {} of {count}{failed}: {}", index + 1, step.title)
}

/// A running agent that sent nothing for this long is quiet.
pub const QUIET_AFTER: u64 = 10 * 60;

/// How long the card's running agent has sent nothing, once that is long
/// enough to say so. Only a marker: nudging is `heartbeat`'s work.
pub fn quiet_for(card: &Card, agent: &Agent, now: u64) -> Option<u64> {
    let over = card.is_finished() || card.merged || card.closed;
    if over || !agent.busy || agent.stopped_by_user || agent.heard == 0 {
        return None;
    }
    Some(now.saturating_sub(agent.heard)).filter(|&silent| silent >= QUIET_AFTER)
}

/// Strip arguments before the command can become a card label or popup text.
pub fn tool_line(line: String) -> String {
    let Some(command) = line.strip_prefix("Running ") else {
        return line;
    };
    match crate::stage::line(command) {
        Some(plain) => plain.to_owned(),
        None => format!("Running {}", command_name(command)),
    }
}

/// What the agent did last in the running turn, in the chat's words.
pub fn activity(agent: &Agent) -> Option<String> {
    if !agent.busy || agent.stopped_by_user || agent.activity.is_empty() {
        return None;
    }
    let step = &agent.activity;
    let over = agent
        .rows
        .last()
        .filter(|row| row.state != stream::State::Running && step != "Thinking");
    Some(match over {
        Some(row) => chatlog::plain(step, row.state == stream::State::Failed),
        None => step.clone(),
    })
}

/// The live line of a card's running worker: `activity`, with the checks
/// counted while it waits for CI ("Waiting for CI 2/3").
pub fn live_line(card: &Card, agent: &Agent) -> Option<String> {
    let line = activity(agent)?;
    if line == "Waiting for CI"
        && let Some(count) = crate::stage::checks(card)
    {
        return Some(format!("{line} {count}"));
    }
    Some(line)
}

/// "12s ago": when the live line came in from the stream.
pub fn since(agent: &Agent, now: u64) -> Option<String> {
    let live = agent.busy && !agent.stopped_by_user && !agent.activity.is_empty();
    (live && agent.activity_at > 0).then(|| {
        format!(
            "{} ago",
            metrics::span(now.saturating_sub(agent.activity_at))
        )
    })
}

/// Percent done: what the agent set, else the share of its steps that are
/// done or skipped, so the bar follows the steps.
pub fn percent(design: &Design) -> Option<u8> {
    if design.progress.is_some() {
        return design.progress;
    }
    let total = design.steps.len();
    let done = design
        .steps
        .iter()
        .filter(|step| matches!(step.state, StepState::Done | StepState::Skipped))
        .count();
    (total > 0).then(|| (done * 100 / total) as u8)
}

/// The program a command runs, with its subcommand for a few well known
/// ones. Arguments can hold secrets, so they are left out.
fn command_name(command: &str) -> String {
    const UNKNOWN: &str = "a command";
    let plain = |word: &str| {
        !word.is_empty()
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    for part in crate::stage::parts(command) {
        let mut words = part.split_whitespace().peekable();
        while let Some(set) = words.next_if(|word| word.contains('=')) {
            // A quoted value may go on in the next words.
            if set.contains(['"', '\'', '\\', '`']) || set.ends_with('=') {
                return UNKNOWN.to_owned();
            }
        }
        let Some(first) = words.next() else { continue };
        // A quoted path may be cut in the middle.
        if first.contains(['"', '\'']) {
            break;
        }
        let program = first.rsplit(['/', '\\']).next().unwrap_or(first);
        let program = program.strip_suffix(".exe").unwrap_or(program);
        if program == "cd" {
            continue;
        }
        if !plain(program) {
            break;
        }
        // A lowercase argument can be a password, a private make target,
        // or a script name. Only display known program/subcommand pairs.
        let sub = words.next().filter(|word| {
            matches!(
                (program, *word),
                (
                    "cargo",
                    "test" | "nextest" | "clippy" | "check" | "build" | "fmt" | "run"
                ) | ("dotnet" | "go", "test" | "build" | "run")
                    | ("docker", "build" | "run" | "compose")
                    | ("gh", "pr" | "issue" | "run" | "repo")
                    | (
                        "git",
                        "commit" | "push" | "diff" | "log" | "status" | "fetch"
                    )
                    | ("make", "test" | "check" | "lint")
                    | (
                        "npm" | "pnpm" | "yarn" | "bun",
                        "test" | "run" | "build" | "lint"
                    )
            )
        });
        return match sub {
            Some(sub) => format!("{program} {sub}"),
            None => program.to_owned(),
        };
    }
    UNKNOWN.to_owned()
}

/// "in Building 12m": how long a card has been in its column, and "just now"
/// under a minute. `since` is 0 when that is not known.
pub fn in_column(column: &str, since: u64, now: u64) -> Option<String> {
    (since > 0).then(|| match now.saturating_sub(since) {
        0..60 => format!("in {column} {}", crate::words::JUST_NOW),
        secs => format!("in {column} {}", metrics::span(secs)),
    })
}

/// The card the sender may change. Who the sender is decides; `card` only
/// says which one they mean.
fn card_for(project: &mut Project, from: AgentId, card: Option<u64>) -> Result<&mut Card, String> {
    let sender = project.agent(from).ok_or("Unknown agent.")?;
    if sender.stopped_by_user {
        return Err("The user stopped you, so the card was not changed.".to_owned());
    }
    let role = sender.role.clone();
    let id = match (&role, card) {
        (Role::Worker { card: own, .. }, None) => *own,
        (Role::Worker { card: own, .. }, Some(id)) if id != *own => {
            return Err(format!("You may only change your own card ({own})."));
        }
        (_, Some(id)) => id,
        (_, None) => return Err("Say which card with \"card\".".to_owned()),
    };
    if matches!(role, Role::Worker { .. }) && queue::stale(project, id) {
        return Err("This task has a newer attempt, so its card was not changed.".to_owned());
    }
    let card = project
        .cards
        .iter_mut()
        .find(|c| c.id == id)
        .ok_or_else(|| format!("There is no card {id}."))?;
    if let Role::Lead { repo } = role
        && card.repo != repo
    {
        return Err(format!("Card {id} belongs to another repo."));
    }
    if card.closed {
        return Err(format!("Card {id} is closed."));
    }
    Ok(card)
}

/// One plain line: no control characters, nothing that reorders or hides
/// text, single spaces.
pub(crate) fn clean(text: &str) -> String {
    let kept: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|&c| !c.is_control() && !invisible(c))
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Direction marks, overrides, tag characters, variation selectors, fillers
/// and other characters that show nothing.
pub(crate) fn invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}'
        | '\u{17B4}' | '\u{17B5}' | '\u{180B}'..='\u{180F}'
        | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}' | '\u{3164}' | '\u{FE00}'..='\u{FE0F}'
        | '\u{FEFF}' | '\u{FFA0}' | '\u{FFF9}'..='\u{FFFB}'
        | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0000}'..='\u{E007F}' | '\u{E0100}'..='\u{E01EF}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::RunEvent;

    /// The demo project with its first worker, that worker's card, its
    /// repo's lead, the other repo's lead and the orchestrator.
    struct Team {
        project: Project,
        worker: AgentId,
        card: u64,
        lead: AgentId,
        other_lead: AgentId,
        chief: AgentId,
    }

    fn team() -> Team {
        let project = crate::demo::state().projects.remove(0);
        let card = &project.cards[0];
        let (worker, card, repo) = (card.worker, card.id, card.repo);
        let lead = project.lead_of(repo).unwrap().id;
        let other_lead = project
            .agents
            .iter()
            .find(|a| matches!(a.role, Role::Lead { repo: r } if r != repo))
            .unwrap()
            .id;
        let chief = project.chief().unwrap().id;
        Team {
            project,
            worker,
            card,
            lead,
            other_lead,
            chief,
        }
    }

    fn step(title: &str) -> Step {
        Step {
            title: title.to_owned(),
            state: StepState::Todo,
        }
    }

    fn steps(project: &Project, card: u64) -> &[Step] {
        &project
            .cards
            .iter()
            .find(|c| c.id == card)
            .unwrap()
            .design
            .steps
    }

    #[test]
    fn only_the_worker_its_lead_and_the_orchestrator_may_change_a_card() {
        let mut t = team();
        let one = [step("Read code")];
        let p = &mut t.project;
        assert!(set_steps(p, t.worker, None, &one).is_ok());
        assert!(set_steps(p, t.worker, Some(t.card), &one).is_ok());
        assert!(set_steps(p, t.lead, Some(t.card), &one).is_ok());
        assert!(set_steps(p, t.chief, Some(t.card), &one).is_ok());

        let another = p.cards[1].id;
        let why = set_steps(p, t.worker, Some(another), &one).unwrap_err();
        assert!(why.contains("only change your own card"));
        assert!(steps(p, another).is_empty());
        let why = set_steps(p, t.other_lead, Some(t.card), &[]).unwrap_err();
        assert!(why.contains("another repo"));
        assert_eq!(steps(p, t.card).len(), 1);
        assert!(set_steps(p, t.lead, None, &one).is_err());
        assert!(set_steps(p, t.chief, Some(9999), &one).is_err());
        assert!(set_steps(p, 9999, Some(t.card), &one).is_err());
    }

    #[test]
    fn a_stop_or_a_closed_card_wins() {
        let mut t = team();
        let one = [step("Read code")];
        t.project.agent_mut(t.worker).unwrap().stopped_by_user = true;
        assert!(set_steps(&mut t.project, t.worker, None, &one).is_err());
        t.project.cards[0].closed = true;
        assert!(set_steps(&mut t.project, t.lead, Some(t.card), &one).is_err());
        assert!(steps(&t.project, t.card).is_empty());
    }

    #[test]
    fn the_status_line_is_cleaned_limited_and_owned() {
        let mut t = team();
        let p = &mut t.project;
        set_status_line(p, t.worker, None, " Tests \u{202E}\n  running ").unwrap();
        let line = |p: &Project, id| {
            p.cards
                .iter()
                .find(|c| c.id == id)
                .unwrap()
                .design
                .status_line
                .clone()
        };
        assert_eq!(line(p, t.card), "Tests running");
        let long = "x".repeat(MAX_CHARS + 1);
        assert!(set_status_line(p, t.worker, None, &long).is_err());
        assert_eq!(line(p, t.card), "Tests running");
        assert!(set_status_line(p, t.other_lead, Some(t.card), "no").is_err());
        assert!(set_status_line(p, t.worker, None, "a b c d e f g h i j k").is_err());
        assert!(set_status_line(p, t.lead, Some(t.card), "").is_ok());
        assert_eq!(line(p, t.card), "");
    }

    #[test]
    fn progress_note_emoji_and_accent_obey_their_limits_and_owner() {
        use serde_json::json;
        let mut t = team();
        let p = &mut t.project;
        let d = |p: &Project, id| p.cards.iter().find(|c| c.id == id).unwrap().design.clone();
        for ok in [0, 55, 100] {
            set_progress(p, t.worker, None, Some(&json!(ok))).unwrap();
        }
        assert_eq!(d(p, t.card).progress, Some(100));
        for bad in [
            json!(-1),
            json!(101),
            json!(300),
            json!(50.5),
            json!("50"),
            json!(true),
        ] {
            assert!(
                set_progress(p, t.worker, None, Some(&bad)).is_err(),
                "{bad}"
            );
        }
        assert_eq!(d(p, t.card).progress, Some(100));
        set_progress(p, t.worker, None, None).unwrap();
        assert_eq!(d(p, t.card).progress, None);

        set_note(p, t.worker, None, " Waiting \u{202E}\n  on CI ").unwrap();
        assert_eq!(d(p, t.card).note, "Waiting on CI");
        let words = vec!["w"; MAX_NOTE_WORDS + 1].join(" ");
        assert!(set_note(p, t.worker, None, &words).is_err());
        assert!(set_note(p, t.worker, None, &"x".repeat(MAX_NOTE_CHARS + 1)).is_err());
        assert_eq!(d(p, t.card).note, "Waiting on CI");

        for ok in [
            "🔧",
            "❤️",
            "👍🏽",
            "🇸🇦",
            "👨\u{200D}👩\u{200D}👧",
            "1\u{FE0F}\u{20E3}",
        ] {
            assert!(is_one_emoji(ok), "{ok}");
        }
        // Other symbols are not emoji, and neither is more than one.
        for bad in [
            "a",
            "ab",
            "🔧🔧",
            "🔧a",
            "",
            " 🔧",
            "1",
            "\u{200D}",
            "🔧\u{200D}",
            "🇸",
            "☃\u{2B1C}",
            "\u{2300}",
            "\u{2B00}",
            "\u{25AA}\u{25AA}",
            "\u{2190}",
            "\u{27C0}",
            "\u{1F000}\u{1F001}",
        ] {
            assert!(!is_one_emoji(bad), "{bad:?}");
        }
        set_emoji(p, t.worker, None, "🔧").unwrap();
        assert!(set_emoji(p, t.worker, None, "🔧🔧").is_err());
        assert!(set_emoji(p, t.worker, None, "\u{2300}").is_err());
        assert_eq!(d(p, t.card).emoji, "🔧");
        set_emoji(p, t.worker, None, "").unwrap();
        assert_eq!(d(p, t.card).emoji, "");

        set_accent(p, t.worker, None, Some("pink")).unwrap();
        assert_eq!(d(p, t.card).accent, Some(Accent::Pink));
        // Status colours, free colour values and unknown names are refused,
        // and the message lists what is allowed.
        for bad in ["red", "orange", "green", "#ff0000", "teal-ish", ""] {
            let why = set_accent(p, t.worker, None, Some(bad)).unwrap_err();
            assert!(why.contains(Accent::NAMES), "{why}");
        }
        assert_eq!(d(p, t.card).accent, Some(Accent::Pink));
        set_accent(p, t.worker, None, None).unwrap();
        assert_eq!(d(p, t.card).accent, None);

        // Who may call is the same rule as the other card tools.
        assert!(set_progress(p, t.other_lead, Some(t.card), Some(&json!(5))).is_err());
        assert!(set_note(p, t.other_lead, Some(t.card), "no").is_err());
        assert!(set_emoji(p, t.other_lead, Some(t.card), "🔧").is_err());
        assert!(set_accent(p, t.other_lead, Some(t.card), None).is_err());
        assert!(set_accent(p, t.lead, None, None).is_err());
        assert!(set_accent(p, t.chief, Some(t.card), None).is_ok());
        assert!(set_note(p, t.chief, Some(9999), "x").is_err());
        assert!(set_progress(p, 9999, Some(t.card), None).is_err());
    }

    #[test]
    fn a_block_with_a_wrong_or_missing_key_is_refused() {
        let read = |text: &str| serde_json::from_str::<Action>(text);
        assert!(read(r#"{"do":"set_progress","percent":10}"#).is_ok());
        assert!(read(r#"{"do":"set_progress","percent":null}"#).is_ok());
        let why = read(r#"{"do":"set_progress","progress":10}"#)
            .unwrap_err()
            .to_string();
        assert!(why.contains("percent"), "{why}");
        assert!(read(r#"{"do":"set_progress"}"#).is_err());
        assert!(read(r#"{"do":"set_accent"}"#).is_err());
        assert!(read(r#"{"do":"set_accent","accent":null}"#).is_ok());
        assert!(read(r#"{"do":"set_note","note":"x"}"#).is_err());
        assert!(read(r#"{"do":"set_emoji","emoji":"🔧","extra":1}"#).is_err());
    }

    #[test]
    fn a_stop_or_a_closed_card_refuses_the_look_tools() {
        use serde_json::json;
        let mut t = team();
        t.project.agent_mut(t.worker).unwrap().stopped_by_user = true;
        let p = &mut t.project;
        assert!(set_progress(p, t.worker, None, Some(&json!(5))).is_err());
        assert!(set_note(p, t.worker, None, "x").is_err());
        assert!(set_emoji(p, t.worker, None, "🔧").is_err());
        assert!(set_accent(p, t.worker, None, Some("blue")).is_err());
        p.agent_mut(t.worker).unwrap().stopped_by_user = false;
        p.cards[0].closed = true;
        assert!(set_progress(p, t.lead, Some(t.card), Some(&json!(5))).is_err());
        assert!(set_note(p, t.lead, Some(t.card), "x").is_err());
        assert!(set_emoji(p, t.lead, Some(t.card), "🔧").is_err());
        assert!(set_accent(p, t.lead, Some(t.card), Some("blue")).is_err());
        assert_eq!(p.cards[0].design, Design::default());
    }

    #[test]
    fn the_look_parts_survive_saving_and_old_files_load() {
        let design = Design {
            progress: Some(40),
            note: "On it".into(),
            emoji: "🔧".into(),
            accent: Some(Accent::Teal),
            ..Design::default()
        };
        let saved = serde_json::to_string(&design).unwrap();
        assert_eq!(serde_json::from_str::<Design>(&saved).unwrap(), design);
        // A file from before these parts existed has none of the keys.
        let mut old = serde_json::to_value(&design).unwrap();
        for key in ["progress", "note", "emoji", "accent"] {
            old.as_object_mut().unwrap().remove(key);
        }
        let loaded: Design = serde_json::from_value(old).unwrap();
        assert_eq!(loaded, Design::default());
        assert_eq!(
            serde_json::from_str::<Design>("{}").unwrap(),
            Design::default()
        );
    }

    #[test]
    fn limits_are_refused_and_change_nothing() {
        let mut t = team();
        let p = &mut t.project;
        let twelve = vec![step("a"); MAX_STEPS];
        assert!(set_steps(p, t.worker, None, &twelve).is_ok());
        for bad in [
            vec![step("a"); MAX_STEPS + 1],
            vec![step("one two three four five six seven")],
            vec![step(&"x".repeat(MAX_CHARS + 1))],
            vec![step("fine"), step(" \u{202E}\n ")],
        ] {
            assert!(set_steps(p, t.worker, None, &bad).is_err());
            assert_eq!(steps(p, t.card).len(), MAX_STEPS);
        }
        // The limit counts characters, not bytes.
        let long = "é".repeat(MAX_CHARS);
        assert!(set_steps(p, t.worker, None, &[step(&long)]).is_ok());
    }

    #[test]
    fn titles_lose_control_and_direction_characters() {
        let mut t = team();
        let raw = step(" Fix\u{0007} the\n\u{202E}login\u{2066}\t page\u{200F} ");
        set_steps(&mut t.project, t.worker, None, &[raw]).unwrap();
        assert_eq!(steps(&t.project, t.card)[0].title, "Fix the login page");
    }

    #[test]
    fn a_step_is_marked_by_its_number() {
        let mut t = team();
        let p = &mut t.project;
        set_steps(p, t.worker, None, &[step("a"), step("b")]).unwrap();
        update_step(p, t.worker, None, 2, StepState::Done).unwrap();
        assert_eq!(steps(p, t.card)[0].state, StepState::Todo);
        assert_eq!(steps(p, t.card)[1].state, StepState::Done);
        for bad in [0, 3, usize::MAX] {
            assert!(update_step(p, t.worker, None, bad, StepState::Done).is_err());
        }
        let why = update_step(p, t.other_lead, Some(t.card), 1, StepState::Done).unwrap_err();
        assert!(why.contains("another repo"));
    }

    #[test]
    fn the_card_names_the_current_step() {
        let mut list = vec![step("a"), step("b"), step("c")];
        assert_eq!(current(&list), "Step 1 of 3: a");
        list[1].state = StepState::Doing;
        assert_eq!(current(&list), "Step 2 of 3: b");
        list[1].state = StepState::Failed;
        assert_eq!(current(&list), "Step 2 of 3 failed: b");
        for step in &mut list {
            step.state = StepState::Done;
        }
        assert_eq!(current(&list), "All 3 steps finished");
    }

    #[test]
    fn steps_show_in_the_middle_of_a_turn_and_are_not_a_last_word() {
        let mut app = crate::tests::test_app();
        let mut t = team();
        for agent in &mut t.project.agents {
            agent.busy = false;
            agent.inbox.clear();
            agent.needs_user = false;
            agent.error.clear();
            agent.resume = Default::default();
            agent.cwd = Default::default();
        }
        app.state.projects = vec![t.project];
        app.state.current = Some(0);
        app.state.projects[0].deliver(t.worker, "lead", "go");
        let _ = app.after_change(0);
        let number = app.turns[&(0, t.worker)].number;
        let run = |app: &mut crate::App, event| {
            let _ = app.update(crate::Message::Run(0, t.worker, number, event));
        };

        let block = "```sugento\n[{\"do\":\"set_steps\",\"steps\":[{\"title\":\"a\",\"state\":\"doing\"}]}]\n```";
        run(&mut app, RunEvent::Text(block.to_owned()));
        assert_eq!(steps(&app.state.projects[0], t.card).len(), 1);

        run(&mut app, RunEvent::Finished { error: None });
        let agent = app.state.projects[0].agent(t.worker).unwrap();
        assert!(agent.silent);
    }

    /// A running worker that was last heard at second 1000.
    fn running(t: &mut Team) -> (Card, Agent) {
        let mut card = t.project.cards[0].clone();
        (card.done, card.finished) = (false, Some(false));
        (card.merged, card.closed) = (false, false);
        let mut agent = t.project.agent(t.worker).unwrap().clone();
        (agent.busy, agent.stopped_by_user, agent.heard) = (true, false, 1000);
        (card, agent)
    }

    #[test]
    fn ten_silent_minutes_make_a_running_card_quiet() {
        let (card, agent) = running(&mut team());
        assert_eq!(quiet_for(&card, &agent, 1000 + QUIET_AFTER - 1), None);
        assert_eq!(
            quiet_for(&card, &agent, 1000 + QUIET_AFTER),
            Some(QUIET_AFTER)
        );
    }

    #[test]
    fn a_finished_closed_or_stopped_card_is_never_quiet() {
        let (card, agent) = running(&mut team());
        let late = 1000 + QUIET_AFTER;
        for change in [
            |c: &mut Card| c.done = true,
            |c: &mut Card| c.finished = Some(true),
            |c: &mut Card| c.merged = true,
            |c: &mut Card| c.closed = true,
        ] {
            let mut card = card.clone();
            change(&mut card);
            assert_eq!(quiet_for(&card, &agent, late), None);
        }
        for change in [
            |a: &mut Agent| a.busy = false,
            |a: &mut Agent| a.stopped_by_user = true,
            // Loaded from disk: nothing was heard yet.
            |a: &mut Agent| a.heard = 0,
        ] {
            let mut agent = agent.clone();
            change(&mut agent);
            assert_eq!(quiet_for(&card, &agent, late), None);
        }
    }

    #[test]
    fn the_activity_follows_the_stream_and_ends_with_the_turn() {
        let (_, mut agent) = running(&mut team());
        agent.activity = "Editing ui.rs".to_owned();
        agent.rows = stream::parse(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t","name":"Edit","input":{}}]}}"#,
        );
        assert_eq!(activity(&agent).as_deref(), Some("Editing ui.rs"));
        agent.rows[0].state = stream::State::Done;
        assert_eq!(activity(&agent).as_deref(), Some("Edited ui.rs"));
        agent.rows[0].state = stream::State::Failed;
        assert_eq!(activity(&agent).as_deref(), Some("Tried to edit ui.rs"));
        agent.activity = "Thinking".to_owned();
        assert_eq!(activity(&agent).as_deref(), Some("Thinking"));
        agent.busy = false;
        assert_eq!(activity(&agent), None);
    }

    #[test]
    fn a_command_shows_its_name_and_nothing_it_was_given() {
        for (command, shown) in [
            ("cargo test --all", "cargo test"),
            ("cd \"C:/a b\" && git push -u origin x", "git push"),
            ("TOKEN=abc123 curl https://x.test", "curl"),
            ("$env:KEY=1; npm run build", "npm run"),
            ("mytool login hunter2", "mytool"),
            ("PASSWORD=\"my secret\" deploy", "a command"),
            ("git -C /srv/secret status", "git"),
            ("make private-token", "make"),
            ("npm secret", "npm"),
            ("cd 'dir; private' && cargo test", "cargo test"),
            ("TOKEN=abc\\ secret deploy", "a command"),
            ("\"C:/Program Files/x.exe\" key", "a command"),
            ("", "a command"),
        ] {
            assert_eq!(command_name(command), shown, "{command}");
        }
    }

    #[test]
    fn the_time_in_a_column_is_said_in_words() {
        assert_eq!(
            in_column("Building", 100, 100 + 12 * 60).as_deref(),
            Some("in Building 12m")
        );
        assert_eq!(in_column("Building", 0, 100), None);
        // Never "0s": under a minute is "just now".
        assert_eq!(
            in_column("Your call", 100, 100).as_deref(),
            Some("in Your call just now")
        );
        assert_eq!(
            in_column("Building", 100, 159).as_deref(),
            Some("in Building just now")
        );
        // A card that moved in the future (a clock change) is not negative.
        assert_eq!(
            in_column("Building", 200, 100).as_deref(),
            Some("in Building just now")
        );
    }

    #[test]
    fn a_card_saved_without_a_design_loads_empty() {
        let mut saved = serde_json::to_value(&team().project.cards[0]).unwrap();
        assert!(saved.as_object_mut().unwrap().remove("design").is_some());
        let card: Card = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(card.design, Design::default());
        // A design with only some parts loads too.
        saved["design"] = serde_json::json!({"steps": [{"title": "a"}]});
        let card: Card = serde_json::from_value(saved).unwrap();
        assert_eq!(card.design.steps, [step("a")]);
        assert!(card.design.badges.is_empty() && card.design.links.is_empty());
        assert_eq!(card.design.status_line, "");
    }

    fn badge(text: &str) -> Badge {
        Badge {
            text: text.to_owned(),
            tone: Tone::Good,
        }
    }

    fn link(label: &str, url: &str) -> Link {
        Link {
            label: label.to_owned(),
            url: url.to_owned(),
        }
    }

    fn design(project: &Project, card: u64) -> &Design {
        &project.cards.iter().find(|c| c.id == card).unwrap().design
    }

    #[test]
    fn badges_obey_their_limits() {
        let mut t = team();
        let p = &mut t.project;
        let four: Vec<Badge> = (0..4).map(|i| badge(&format!("b{i}"))).collect();
        assert!(set_badges(p, t.worker, None, &four).is_ok());
        let five: Vec<Badge> = (0..5).map(|i| badge(&format!("b{i}"))).collect();
        assert!(set_badges(p, t.worker, None, &five).is_err());
        assert!(set_badges(p, t.worker, None, &[badge(&"x".repeat(16))]).is_ok());
        assert!(set_badges(p, t.worker, None, &[badge(&"x".repeat(17))]).is_err());
        assert!(set_badges(p, t.worker, None, &[badge("  \u{202E} ")]).is_err());
        // A refused call changes nothing; text is cleaned.
        set_badges(p, t.worker, None, &[badge("a\u{202E}  b\nc")]).unwrap();
        assert!(set_badges(p, t.worker, None, &five).is_err());
        assert_eq!(design(p, t.card).badges, [badge("a b c")]);
    }

    #[test]
    fn fields_obey_their_limits() {
        let mut t = team();
        let p = &mut t.project;
        let f = |l: &str, v: &str| Field {
            label: l.to_owned(),
            value: v.to_owned(),
        };
        let six: Vec<Field> = (0..6).map(|i| f(&format!("l{i}"), "v")).collect();
        assert!(set_fields(p, t.worker, None, &six).is_ok());
        let seven: Vec<Field> = (0..7).map(|i| f(&format!("l{i}"), "v")).collect();
        assert!(set_fields(p, t.worker, None, &seven).is_err());
        assert!(set_fields(p, t.worker, None, &[f(&"l".repeat(20), &"v".repeat(60))]).is_ok());
        assert!(set_fields(p, t.worker, None, &[f(&"l".repeat(21), "v")]).is_err());
        assert!(set_fields(p, t.worker, None, &[f("l", &"v".repeat(61))]).is_err());
        assert!(set_fields(p, t.worker, None, &[f("", "v")]).is_err());
        assert_eq!(design(p, t.card).fields.len(), 1);
    }

    #[test]
    fn links_obey_their_limits_and_only_https_passes() {
        let mut t = team();
        let p = &mut t.project;
        let ok = link("Docs", "https://example.com/a?b=1#c");
        assert!(set_links(p, t.worker, None, std::slice::from_ref(&ok)).is_ok());
        let five = vec![ok.clone(); 5];
        assert!(set_links(p, t.worker, None, &five).is_err());
        assert!(set_links(p, t.worker, None, &[link(&"l".repeat(31), "https://a.io")]).is_err());
        for bad in [
            "http://example.com",
            "javascript:alert(1)",
            "file:///C:/x",
            "https://",
            "https://localhost/x",
            "https://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.example.com/",
            "https://exa mple.com",
            "https://user:pw@example.com",
            "https://example.com\\evil",
            "https://example.com/\u{202E}",
            "https://ex_ample.com",
            "https://example.com:0/",
            "https://example.com:65536/",
            "https://example.com:/",
            "https://example.com/?a=1&calc.exe\"",
            "https://example.com/a^b",
            "https://example.com/a|b",
            "https://example.com/a<b>",
            "https://example.com/a`b",
            "https://example.com/$(x)",
            "https://example.com/a;b",
            "https://example.com/a'b",
            "https://example.com/%zz",
            "https://example.com/%4",
            "https://example.com/a\nb",
            "https://exämple.com/",
            "ftp://example.com",
            "",
        ] {
            assert!(
                set_links(p, t.worker, None, &[link("x", bad)]).is_err(),
                "{bad}"
            );
        }
        assert_eq!(design(p, t.card).links, [ok]);
        for good in [
            "https://example.com",
            "https://a.b-c.example.co.uk:8443/p/a_t-h.x~y?q=1&r=2+3,4#frag:1",
            "https://xn--bcher-kva.example/%C3%A4",
        ] {
            assert_eq!(https_url(good).as_deref(), Some(good), "{good}");
        }
        // `&` is allowed in a query; opening never goes through a shell (see main).
        assert!(https_url("https://example.com/?a=1&calc.exe").is_some());
        assert_eq!(
            link_host("https://Example.com:8080/x").as_deref(),
            Some("example.com")
        );
    }

    #[test]
    fn only_the_right_agents_change_badges_fields_and_links() {
        let mut t = team();
        let p = &mut t.project;
        let one = [badge("x")];
        assert!(set_badges(p, t.lead, Some(t.card), &one).is_ok());
        assert!(set_badges(p, t.chief, Some(t.card), &one).is_ok());
        let another = p.cards[1].id;
        let why = set_links(p, t.worker, Some(another), &[]).unwrap_err();
        assert!(why.contains("own card"), "{why}");
        assert!(set_fields(p, t.other_lead, Some(t.card), &[]).is_err());
        assert!(set_badges(p, t.lead, None, &one).is_err());
        let why = set_badges(p, t.chief, Some(9999), &one).unwrap_err();
        assert!(why.contains("no card"), "{why}");
        assert!(set_badges(p, 9999, Some(t.card), &one).is_err());
    }

    #[test]
    fn a_working_card_never_looks_stuck() {
        let t = team();
        let mut card = t.project.cards[0].clone();
        let mut agent = t.project.agent(t.worker).unwrap().clone();
        card.design.steps.clear();
        card.merged = false;
        card.closed = false;
        agent.busy = true;
        agent.stopped_by_user = false;
        agent.heard = 1000;
        // With steps: the card says which step it is on.
        card.design.steps = vec![step("Reading the code"), step("Building")];
        card.design.steps[0].state = StepState::Doing;
        assert_eq!(current(&card.design.steps), "Step 1 of 2: Reading the code");
        // Without steps: the latest activity is shown.
        agent.activity = "Edited ui.rs".to_owned();
        assert_eq!(activity(&agent).as_deref(), Some("Edited ui.rs"));
        // Before 10 quiet minutes nothing is said; after, it says so.
        assert_eq!(quiet_for(&card, &agent, 1000 + QUIET_AFTER - 1), None);
        assert!(quiet_for(&card, &agent, 1000 + QUIET_AFTER).is_some());
    }
}
