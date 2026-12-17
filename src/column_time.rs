//! How long cards usually stay in each column, so the orchestrator can split
//! a column where cards sit so long they look stuck (#500). Only stays the
//! app saw from start to end count: nothing is guessed.

use serde::{Deserialize, Serialize};

use crate::model::{Kind, Project};

/// A usual stay this long is slow.
const SLOW: u64 = 15 * 60;
/// ... when it is also this many times the other columns' usual stay.
const TIMES: u64 = 3;
/// Stays needed behind each number before it means anything.
const SAMPLES: u32 = 3;
/// After this many stays both numbers are halved, so recent work weighs most.
const KEEP: u32 = 20;
/// A longer stay is the computer asleep or a long pause, not the column.
const CAP: u64 = 6 * 60 * 60;

/// Where the cards are and how long they stayed, per project.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Watch {
    /// Where each card was at the last look. Not saved: a stay that began
    /// while the app was closed is not counted.
    #[serde(skip)]
    seen: Vec<Seen>,
    /// The first look since the app started was made.
    #[serde(skip)]
    looked: bool,
    /// Finished stays per column.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    stays: Vec<Stays>,
    /// Columns the orchestrator heard about already: it is told once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    told: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq)]
struct Seen {
    card: u64,
    column: u64,
    since: u64,
    /// The app saw the card arrive, so the stay is whole.
    whole: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Stays {
    column: u64,
    total: u64,
    count: u32,
}

/// Only work that is moving counts: waiting for the user, done and shipped
/// columns are slow on purpose.
fn counts(kind: Kind) -> bool {
    matches!(kind, Kind::Working | Kind::InReview)
}

/// Looks where every card is now and notes the stays that ended. Returns
/// true when the orchestrator got a note, so the caller saves.
pub fn watch(project: &mut Project, now: u64) -> bool {
    let mut ended = Vec::new();
    let mut seen = Vec::new();
    let first = !project.column_time.looked;
    for card in &project.cards {
        if card.is_archived() {
            continue;
        }
        let Some(column) = crate::stage::shown(project, card).map(|c| c.id) else {
            continue;
        };
        let before = project.column_time.seen.iter().find(|s| s.card == card.id);
        let now_seen = match before {
            Some(was) if was.column == column => was.clone(),
            Some(was) => {
                if was.whole {
                    ended.push((was.column, now.saturating_sub(was.since)));
                }
                Seen {
                    card: card.id,
                    column,
                    since: now,
                    whole: true,
                }
            }
            // A card that is there at the first look may have been there a
            // while; a new card later is seen as it arrives.
            None => Seen {
                card: card.id,
                column,
                since: now,
                whole: !first,
            },
        };
        seen.push(now_seen);
    }
    let watch = &mut project.column_time;
    watch.seen = seen;
    watch.looked = true;
    for (column, secs) in ended {
        let kind = project
            .columns
            .iter()
            .find(|c| c.id == column)
            .map(|c| c.kind);
        if kind.is_some_and(counts) && secs <= CAP {
            add(&mut project.column_time, column, secs);
        }
    }
    // Columns that are gone are forgotten.
    let ids: Vec<u64> = project.columns.iter().map(|c| c.id).collect();
    let watch = &mut project.column_time;
    watch.stays.retain(|s| ids.contains(&s.column));
    watch.told.retain(|id| ids.contains(id));
    tell(project)
}

fn add(watch: &mut Watch, column: u64, secs: u64) {
    let at = match watch.stays.iter().position(|s| s.column == column) {
        Some(at) => at,
        None => {
            watch.stays.push(Stays {
                column,
                total: 0,
                count: 0,
            });
            watch.stays.len() - 1
        }
    };
    let stays = &mut watch.stays[at];
    if stays.count >= KEEP {
        stays.total /= 2;
        stays.count /= 2;
    }
    stays.total += secs;
    stays.count += 1;
}

/// How long cards usually stay in this column, once enough of them did.
pub fn usual(project: &Project, column: u64) -> Option<u64> {
    project
        .column_time
        .stays
        .iter()
        .find(|s| s.column == column && s.count >= SAMPLES)
        .map(|s| s.total / u64::from(s.count))
}

/// The slowest column that stands out: its id, its usual stay and the usual
/// stay in the other columns that count.
fn slow(project: &Project) -> Option<(u64, u64, u64)> {
    let known: Vec<&Stays> = project
        .column_time
        .stays
        .iter()
        .filter(|s| s.count >= SAMPLES)
        .filter(|s| project.column(s.column).is_some_and(|c| counts(c.kind)))
        .collect();
    known
        .iter()
        .filter(|s| !project.column_time.told.contains(&s.column))
        .filter_map(|s| {
            let usual = s.total / u64::from(s.count);
            let (total, count) = known
                .iter()
                .filter(|o| o.column != s.column)
                .fold((0, 0), |(t, c), o| (t + o.total, c + u64::from(o.count)));
            let others = total.checked_div(count)?;
            (usual >= SLOW && usual >= TIMES * others.max(1)).then_some((s.column, usual, others))
        })
        .max_by_key(|(_, usual, _)| *usual)
}

/// Gives the orchestrator one note about a slow column, with its next
/// message: it is not worth a turn of its own.
fn tell(project: &mut Project) -> bool {
    let Some((column, usual, others)) = slow(project) else {
        return false;
    };
    let Some(name) = project.column(column).map(|c| c.name.clone()) else {
        return false;
    };
    let Some(chief) = project.chief().map(|a| a.id) else {
        return false;
    };
    let span = crate::metrics::span;
    let note = format!(
        "[from system] Cards usually stay about {} in `{name}`, against about {} in the other work and review columns, so they look stuck there. Split `{name}` where the work changes hands, or ask the lead to put steps on those cards, and say why in one quiet line.",
        span(usual),
        span(others),
    );
    let Some(agent) = project.agent_mut(chief) else {
        return false;
    };
    agent.notes.push(note);
    project.column_time.told.push(column);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Card;

    const MIN: u64 = 60;

    /// The demo project, its cards gone but one, with its four columns.
    fn project() -> Project {
        let mut project = crate::demo::state().projects.remove(0);
        project.cards.truncate(1);
        let card = &mut project.cards[0];
        card.marks = Default::default();
        card.merged = false;
        card.closed = false;
        card.kind = Kind::Working;
        for agent in &mut project.agents {
            agent.notes.clear();
        }
        project
    }

    fn card(project: &mut Project) -> &mut Card {
        &mut project.cards[0]
    }

    /// The column a card of this kind is drawn in.
    fn column(project: &Project, kind: Kind) -> u64 {
        let mut card = project.cards[0].clone();
        card.kind = kind;
        crate::stage::shown(project, &card).unwrap().id
    }

    fn notes(project: &Project) -> Vec<String> {
        project.chief().unwrap().notes.clone()
    }

    /// Runs `times` cards through Working (`work` seconds) then review
    /// (`check` seconds), starting at `at`; returns the time after.
    fn run(project: &mut Project, mut at: u64, times: usize, work: u64, check: u64) -> u64 {
        for _ in 0..times {
            card(project).kind = Kind::Working;
            watch(project, at);
            at += work;
            card(project).kind = Kind::InReview;
            watch(project, at);
            at += check;
            card(project).kind = Kind::Ready;
            watch(project, at);
            at += MIN;
        }
        at
    }

    /// The first look starts the app's watch.
    fn started(at: u64) -> Project {
        let mut project = project();
        card(&mut project).kind = Kind::Ready;
        watch(&mut project, at);
        project
    }

    #[test]
    fn a_column_much_slower_than_the_others_is_told_once() {
        let mut project = started(1000);
        let at = run(&mut project, 1000, 3, 40 * MIN, 5 * MIN);
        let working = column(&project, Kind::Working);
        assert_eq!(usual(&project, working), Some(40 * MIN));
        let notes = notes(&project);
        assert_eq!(notes.len(), 1, "{notes:?}");
        let name = &project.column(working).unwrap().name;
        assert!(notes[0].contains(&format!("`{name}`")), "{}", notes[0]);
        assert!(notes[0].contains("about 40m") && notes[0].contains("about 5m"));
        // More slow cards do not nag.
        run(&mut project, at, 3, 40 * MIN, 5 * MIN);
        assert_eq!(self::notes(&project).len(), 1);
    }

    #[test]
    fn nothing_is_said_without_enough_cards_or_a_real_difference() {
        // Two cards are not enough.
        let mut project = started(0);
        run(&mut project, 0, 2, 40 * MIN, 5 * MIN);
        assert!(notes(&project).is_empty());
        // Slow everywhere is not one slow column.
        let mut project = started(0);
        run(&mut project, 0, 4, 40 * MIN, 30 * MIN);
        assert!(notes(&project).is_empty());
        // Much longer, but short: a 6-minute column is not stuck.
        let mut project = started(0);
        run(&mut project, 0, 4, 6 * MIN, MIN);
        assert!(notes(&project).is_empty());
    }

    #[test]
    fn waiting_and_done_columns_do_not_count() {
        let mut project = started(0);
        let mut at = run(&mut project, 0, 3, 5 * MIN, 5 * MIN);
        // Cards that wait an hour for the user are not slow work.
        for _ in 0..4 {
            card(&mut project).kind = Kind::NeedsYou;
            watch(&mut project, at);
            at += 60 * MIN;
            card(&mut project).kind = Kind::Working;
            watch(&mut project, at);
            at += MIN;
        }
        assert_eq!(usual(&project, column(&project, Kind::NeedsYou)), None);
        assert!(notes(&project).is_empty());
    }

    #[test]
    fn a_stay_the_app_did_not_see_start_is_not_counted() {
        let mut project = project();
        // Already in Working when the app starts, and it leaves soon after.
        watch(&mut project, 0);
        card(&mut project).kind = Kind::InReview;
        watch(&mut project, 50 * MIN);
        let working = column(&project, Kind::Working);
        assert!(
            project
                .column_time
                .stays
                .iter()
                .all(|s| s.column != working)
        );
        // A night asleep is not a stay either.
        card(&mut project).kind = Kind::Working;
        watch(&mut project, 60 * MIN);
        card(&mut project).kind = Kind::InReview;
        watch(&mut project, 60 * MIN + CAP + 1);
        assert!(
            project
                .column_time
                .stays
                .iter()
                .all(|s| s.column != working)
        );
    }

    #[test]
    fn a_removed_column_is_forgotten() {
        let mut project = started(0);
        run(&mut project, 0, 3, 40 * MIN, 5 * MIN);
        let working = column(&project, Kind::Working);
        assert!(project.column_time.told.contains(&working));
        project.columns.retain(|c| c.id != working);
        watch(&mut project, 10_000_000);
        assert!(project.column_time.told.is_empty());
        assert!(
            project
                .column_time
                .stays
                .iter()
                .all(|s| s.column != working)
        );
    }

    #[test]
    fn old_stays_weigh_less_than_new_ones() {
        let mut watch = Watch::default();
        for _ in 0..KEEP {
            add(&mut watch, 1, 60 * MIN);
        }
        for _ in 0..KEEP / 2 {
            add(&mut watch, 1, 0);
        }
        let stays = &watch.stays[0];
        assert!(stays.count <= KEEP);
        assert_eq!(stays.total / u64::from(stays.count), 30 * MIN);
    }

    #[test]
    fn saved_data_keeps_stays_and_not_where_cards_were() {
        let mut project = started(0);
        run(&mut project, 0, 3, 40 * MIN, 5 * MIN);
        let saved = serde_json::to_string(&project.column_time).unwrap();
        let back: Watch = serde_json::from_str(&saved).unwrap();
        assert_eq!(back.stays, project.column_time.stays);
        assert!(back.seen.is_empty() && !back.looked);
        // Data from before this loads as an empty watch.
        assert_eq!(
            serde_json::from_str::<Watch>("{}").unwrap(),
            Watch::default()
        );
    }
}
