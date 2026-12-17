//! Where the columns of a board are, and how they come, go and move.
//! Nothing here draws; `ui` does.

use std::collections::HashMap;
use std::time::Instant;

use crate::model::BoardColumn;

/// A column is never narrower than this, so a card's title and model chip
/// stay readable. When the columns do not fit, the board scrolls sideways.
pub const MIN_COLUMN: f32 = 264.0;
/// Width of a collapsed column.
pub const STRIP: f32 = 44.0;

/// Seconds a new column takes to grow in.
const GROW: f32 = 0.45;
/// Seconds between two columns born together.
const STAGGER: f32 = 0.08;
/// Seconds a removed column waits for its cards to leave.
const LINGER: f32 = 0.65;
/// Seconds it then takes to shrink away.
const CLOSE: f32 = 0.35;
/// Seconds columns take to slide into a new order.
const SLIDE: f32 = 0.35;
/// Seconds a title takes to cross-fade into a new name.
const FADE_NAME: f32 = 0.5;

/// Which columns are collapsed in a board `room` wide. `choice` is what the
/// user said about each (`None`: nothing). While they all fit, only the ones
/// the user collapsed are; when they do not, empty ones collapse by
/// themselves. One column always stays open.
pub fn folds(room: f32, choice: &[Option<bool>], empty: &[bool]) -> Vec<bool> {
    let mut folded: Vec<bool> = choice.iter().map(|c| *c == Some(true)).collect();
    if min_width(&folded) > room {
        for (at, fold) in folded.iter_mut().enumerate() {
            *fold |= choice[at].is_none() && empty[at];
        }
    }
    if !folded.is_empty() && folded.iter().all(|&fold| fold) {
        let open = choice.iter().position(|c| c.is_none()).unwrap_or(0);
        folded[open] = false;
    }
    folded
}

/// The narrowest these columns can be, with a one-pixel line between them.
pub fn min_width(folded: &[bool]) -> f32 {
    let columns: f32 = folded
        .iter()
        .map(|&fold| if fold { STRIP } else { MIN_COLUMN })
        .sum();
    columns + folded.len().saturating_sub(1) as f32
}

/// The width of each column when they share `room`: collapsed ones are
/// strips, the open ones split the rest and never get narrower than
/// `MIN_COLUMN`.
pub fn widths(room: f32, folded: &[bool]) -> Vec<f32> {
    let strips = folded.iter().filter(|&&fold| fold).count();
    let open = (folded.len() - strips).max(1) as f32;
    let rest = room - strips as f32 * STRIP - folded.len().saturating_sub(1) as f32;
    let share = (rest / open).floor().max(MIN_COLUMN);
    folded
        .iter()
        .map(|&fold| if fold { STRIP } else { share })
        .collect()
}

/// When sideways scrolling is necessary, size the open lanes so the
/// viewport ends between columns. Account for any folded strips on page one.
pub fn page_width(room: f32, folded: &[bool]) -> f32 {
    let mut remaining = room;
    let mut open = 0;
    for &strip in folded {
        let width = if strip { STRIP } else { MIN_COLUMN };
        if remaining < width {
            break;
        }
        remaining -= width + 1.0;
        open += usize::from(!strip);
    }
    if open == 0 {
        return min_width(folded);
    }
    let extra = ((remaining + 1.0).max(0.0) / open as f32).floor();
    min_width(folded) + extra * folded.iter().filter(|&&strip| !strip).count() as f32
}

/// Where one column, or one copy of it on a board, lies from side to side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub id: u64,
    pub left: f32,
    pub right: f32,
}

/// Whether enough of a column is in the window to read it: half of it, or
/// half the window when the window is narrower than the column.
pub fn in_view(span: Span, view: f32, width: f32) -> bool {
    let shown = span.right.min(view + width) - span.left.max(view);
    shown >= ((span.right - span.left).min(width) / 2.0).max(1.0)
}

/// Whether columns are cut off to the left and to the right of the window.
pub fn hidden(spans: &[Span], view: f32, width: f32) -> (bool, bool) {
    (
        spans.iter().any(|s| s.left < view - 1.0),
        spans.iter().any(|s| s.right > view + width + 1.0),
    )
}

/// Room left beside a column the view jumps to.
const MARGIN: f32 = 20.0;

/// Where to scroll so this column is in the middle, but not past the first
/// or the last column.
pub fn jump(spans: &[Span], to: Span, width: f32) -> f32 {
    let (first, last) = ends(spans);
    let centred = (to.left + to.right - width) / 2.0;
    // A column wider than the window shows from its left side.
    centred
        .min(to.left)
        .min(last + MARGIN - width)
        .max(first - MARGIN)
        .max(0.0)
}

/// Put the first incomplete column on the next page in full view. When a
/// column itself is wider than the viewport, pan through it instead.
pub fn page(spans: &[Span], view: f32, width: f32, right: bool) -> f32 {
    let (first, last) = ends(spans);
    let to = if right {
        spans
            .iter()
            .find(|s| s.right > view + width + 1.0)
            .map(|s| s.left - MARGIN)
            .filter(|&x| x > view + 1.0)
            .unwrap_or(view + width * 0.8)
            .min(last + MARGIN - width)
    } else {
        spans
            .iter()
            .rev()
            .find(|s| s.left < view - 1.0)
            .map(|s| s.right + MARGIN - width)
            .filter(|&x| x < view - 1.0)
            .unwrap_or(view - width * 0.8)
            .max(first - MARGIN)
    };
    to.max(0.0)
}

fn ends(spans: &[Span]) -> (f32, f32) {
    spans
        .iter()
        .fold((f32::MAX, 0.0), |(first, last): (f32, f32), s| {
            (first.min(s.left), last.max(s.right))
        })
}

/// When none of the `wanted` columns is in the window: the nearest one, and
/// whether it is off to the left.
pub fn out_of_view(wanted: &[Span], view: f32, width: f32) -> Option<(bool, Span)> {
    if wanted.iter().any(|&s| in_view(s, view, width)) {
        return None;
    }
    let middle = view + width / 2.0;
    let far = |s: &Span| ((s.left + s.right) / 2.0 - middle).abs();
    let nearest = *wanted.iter().min_by(|a, b| far(a).total_cmp(&far(b)))?;
    Some(((nearest.left + nearest.right) / 2.0 < middle, nearest))
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn since(now: Instant, at: Instant) -> f32 {
    now.saturating_duration_since(at).as_secs_f32()
}

/// A column to draw: how far it has grown (0 to 1), and whether it is on its
/// way out.
pub struct Drawn<'a> {
    pub column: &'a BoardColumn,
    pub grow: f32,
    pub closing: bool,
}

/// The columns of one project as they were at the last look.
#[derive(Default)]
struct Seen {
    columns: Vec<BoardColumn>,
    born: HashMap<u64, Instant>,
    /// The old name of a renamed column.
    renamed: HashMap<u64, (String, Instant)>,
    /// Removed columns, with the place they had.
    closing: Vec<(usize, BoardColumn, Instant)>,
    /// The order before the last reorder.
    reordered: Option<(Vec<u64>, Instant)>,
}

/// Remembers the columns of every project, to animate what changes.
#[derive(Default)]
pub struct Motion {
    projects: HashMap<usize, Seen>,
}

impl Motion {
    /// Notes the columns a project's board shows now. The first look at a
    /// project animates nothing; neither does `still` (reduce motion).
    /// Called on every tick, so it copies the columns only when they changed.
    pub fn watch<'a>(
        &mut self,
        project: usize,
        shown: impl Iterator<Item = &'a BoardColumn> + Clone,
        still: bool,
        at: Instant,
    ) {
        let first = !self.projects.contains_key(&project);
        let seen = self.projects.entry(project).or_default();
        seen.born.retain(|_, born| since(at, *born) < GROW);
        seen.renamed
            .retain(|_, (_, when)| since(at, *when) < FADE_NAME);
        seen.closing
            .retain(|(_, _, when)| since(at, *when) < LINGER + CLOSE);
        if seen
            .reordered
            .as_ref()
            .is_some_and(|(_, when)| since(at, *when) >= SLIDE)
        {
            seen.reordered = None;
        }
        if shown.clone().eq(seen.columns.iter()) {
            return;
        }
        let now_shown: Vec<BoardColumn> = shown.cloned().collect();
        if !first && !still {
            let ids = |columns: &[BoardColumn]| columns.iter().map(|c| c.id).collect::<Vec<_>>();
            let (before, after) = (ids(&seen.columns), ids(&now_shown));
            let mut newborn = 0;
            for column in &now_shown {
                match seen.columns.iter().find(|c| c.id == column.id) {
                    None => {
                        // A start in the future: one after another.
                        let wait = std::time::Duration::from_secs_f32(newborn as f32 * STAGGER);
                        seen.born.insert(column.id, at + wait);
                        seen.closing.retain(|(_, c, _)| c.id != column.id);
                        newborn += 1;
                    }
                    Some(old) if old.name != column.name => {
                        seen.renamed.insert(column.id, (old.name.clone(), at));
                    }
                    Some(_) => {}
                }
            }
            for (place, column) in seen.columns.iter().enumerate() {
                if !after.contains(&column.id) {
                    seen.closing.push((place, column.clone(), at));
                }
            }
            let kept: Vec<u64> = before
                .iter()
                .copied()
                .filter(|id| after.contains(id))
                .collect();
            let still_there: Vec<u64> = after
                .iter()
                .copied()
                .filter(|id| before.contains(id))
                .collect();
            if kept != still_there {
                seen.reordered = Some((before, at));
            }
        }
        seen.columns = now_shown;
    }

    /// Is a column being born, renamed, removed or moved? Then the board
    /// needs fast ticks (watch() drops each one when its time is over).
    pub fn moving(&self) -> bool {
        self.projects.values().any(|seen| {
            !seen.born.is_empty()
                || !seen.renamed.is_empty()
                || !seen.closing.is_empty()
                || seen.reordered.is_some()
        })
    }

    /// The columns to draw: the ones `shown` now, and removed ones that are
    /// still leaving, in their old places.
    pub fn drawn<'a>(
        &'a self,
        project: usize,
        shown: Vec<&'a BoardColumn>,
        at: Instant,
    ) -> Vec<Drawn<'a>> {
        let seen = self.projects.get(&project);
        let mut drawn: Vec<Drawn<'a>> = shown
            .into_iter()
            .map(|column| {
                let grow = seen
                    .and_then(|s| s.born.get(&column.id))
                    .map_or(1.0, |&born| ease(since(at, born) / GROW));
                Drawn {
                    column,
                    grow,
                    closing: false,
                }
            })
            .collect();
        for (place, column, when) in seen.map_or(&[][..], |s| &s.closing) {
            let grow = 1.0 - ease((since(at, *when) - LINGER) / CLOSE);
            drawn.insert(
                (*place).min(drawn.len()),
                Drawn {
                    column,
                    grow,
                    closing: true,
                },
            );
        }
        drawn
    }

    /// The old name of a column being renamed, and how far the cross-fade
    /// has come.
    pub fn renaming(&self, project: usize, column: u64, at: Instant) -> Option<(&str, f32)> {
        let (old, when) = self.projects.get(&project)?.renamed.get(&column)?;
        let t = since(at, *when) / FADE_NAME;
        (t < 1.0).then_some((old.as_str(), t))
    }

    /// How far each column still is from its place after a reorder, to the
    /// side. `lanes` are the columns now: id and the room each takes.
    pub fn slides(&self, project: usize, lanes: &[(u64, f32)], at: Instant) -> Vec<f32> {
        let still = vec![0.0; lanes.len()];
        let Some((old, when)) = self
            .projects
            .get(&project)
            .and_then(|s| s.reordered.as_ref())
        else {
            return still;
        };
        let left = 1.0 - ease(since(at, *when) / SLIDE);
        let width = |id: u64| lanes.iter().find(|l| l.0 == id).map(|l| l.1);
        lanes
            .iter()
            .enumerate()
            .map(|(place, &(id, _))| {
                if !old.contains(&id) {
                    return 0.0;
                }
                let now: f32 = lanes[..place].iter().map(|l| l.1).sum();
                let before: f32 = old
                    .iter()
                    .take_while(|&&other| other != id)
                    .filter_map(|&other| width(other))
                    .sum();
                (before - now) * left
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::model::default_columns;

    fn span(id: u64, left: f32, right: f32) -> Span {
        Span { id, left, right }
    }

    #[test]
    fn columns_share_a_wide_window() {
        assert_eq!(widths(1603.0, &[false; 4]), [400.0; 4]);
        // Exactly the narrowest that fits, and one pixel less.
        assert_eq!(widths(1059.0, &[false; 4]), [MIN_COLUMN; 4]);
        assert_eq!(widths(1058.0, &[false; 4]), [MIN_COLUMN; 4]);
        assert!(min_width(&[false; 4]) > 1058.0);
        assert_eq!(widths(2567.0, &[false; 8]), [320.0; 8]);
        assert_eq!(widths(200.0, &[false]), [MIN_COLUMN]);
    }

    #[test]
    fn the_first_page_ends_after_a_whole_column() {
        // Default desktop window with both panes open and room for the arrow.
        let folded = [false; 4];
        let lanes = widths(page_width(800.0, &folded), &folded);
        assert_eq!(lanes, [266.0; 4]);
        assert_eq!(lanes[..3].iter().sum::<f32>() + 2.0, 800.0);
        let folded = [false, true, false, false];
        assert_eq!(
            widths(page_width(640.0, &folded), &folded),
            [297.0, STRIP, 297.0, 297.0]
        );
        assert_eq!(page_width(100.0, &folded), min_width(&folded));
    }

    #[test]
    fn a_strip_leaves_the_rest_to_the_open_columns() {
        let folded = [false, true, false];
        assert_eq!(widths(846.0, &folded), [400.0, STRIP, 400.0]);
        assert_eq!(min_width(&folded), 574.0);
    }

    #[test]
    fn empty_columns_collapse_only_when_they_do_not_fit() {
        let (choice, empty) = ([None; 3], [false, true, false]);
        assert_eq!(folds(1000.0, &choice, &empty), [false; 3]);
        assert_eq!(folds(700.0, &choice, &empty), [false, true, false]);
        // The user's word wins both ways.
        let choice = [Some(true), Some(false), None];
        assert_eq!(folds(700.0, &choice, &empty), [true, false, false]);
        assert_eq!(folds(5000.0, &choice, &empty), [true, false, false]);
    }

    #[test]
    fn one_column_always_stays_open() {
        assert_eq!(folds(100.0, &[None; 3], &[true; 3]), [false, true, true]);
        let all = [Some(true); 2];
        assert_eq!(folds(5000.0, &all, &[false; 2]), [false, true]);
        assert!(folds(100.0, &[], &[]).is_empty());
    }

    #[test]
    fn a_column_out_of_view_is_found_on_its_side() {
        let wanted = [span(1, 0.0, 300.0)];
        assert_eq!(out_of_view(&wanted, 0.0, 800.0), None);
        // Half of it is enough to read it.
        assert_eq!(out_of_view(&wanted, 150.0, 800.0), None);
        assert_eq!(out_of_view(&wanted, 151.0, 800.0), Some((true, wanted[0])));
        let right = [span(2, 1200.0, 1500.0)];
        assert_eq!(out_of_view(&right, 0.0, 800.0), Some((false, right[0])));
        assert_eq!(out_of_view(&[], 0.0, 800.0), None);
        // A window narrower than a column still counts it as seen.
        assert!(in_view(wanted[0], 0.0, 100.0));
    }

    #[test]
    fn jumps_and_arrows_stop_at_the_ends() {
        let spans = [
            span(1, 100.0, 400.0),
            span(2, 401.0, 701.0),
            span(3, 702.0, 1002.0),
        ];
        assert_eq!(hidden(&spans, 80.0, 500.0), (false, true));
        assert_eq!(hidden(&spans, 600.0, 500.0), (true, false));
        assert_eq!(jump(&spans, spans[0], 500.0), 80.0);
        assert_eq!(jump(&spans, spans[2], 500.0), 522.0);
        assert_eq!(jump(&spans, spans[1], 500.0), 301.0);
        assert_eq!(page(&spans, 80.0, 500.0, true), 381.0);
        assert_eq!(page(&spans, 480.0, 500.0, true), 522.0);
        assert_eq!(page(&spans, 300.0, 500.0, false), 80.0);
    }

    fn after(start: Instant, seconds: f32) -> Instant {
        start + Duration::from_secs_f32(seconds)
    }

    fn grown(motion: &Motion, columns: &[BoardColumn], at: Instant) -> Vec<f32> {
        let shown = columns.iter().collect();
        motion.drawn(0, shown, at).iter().map(|d| d.grow).collect()
    }

    #[test]
    fn new_columns_grow_in_one_after_another() {
        let start = Instant::now();
        let mut motion = Motion::default();
        // A new project has no columns, then gets them all.
        motion.watch(0, [].iter(), false, start);
        let columns = default_columns()[..4].to_vec();
        motion.watch(0, columns.iter(), false, start);
        assert_eq!(grown(&motion, &columns, start), [0.0; 4]);
        let early = grown(&motion, &columns, after(start, 0.2));
        assert!(early[0] > early[1] && early[1] > early[2] && early[2] > early[3]);
        assert_eq!(grown(&motion, &columns, after(start, 1.0)), [1.0; 4]);
    }

    #[test]
    fn the_first_look_and_reduced_motion_animate_nothing() {
        let start = Instant::now();
        let mut motion = Motion::default();
        let columns = default_columns()[..4].to_vec();
        motion.watch(0, columns.iter(), false, start);
        assert_eq!(grown(&motion, &columns, start), [1.0; 4]);
        let mut changed = columns.clone();
        changed.swap(0, 1);
        changed[0].name = "QA".to_owned();
        changed.pop();
        motion.watch(0, changed.iter(), true, start);
        assert_eq!(grown(&motion, &changed, start), [1.0; 3]);
        assert!(motion.renaming(0, changed[0].id, start).is_none());
    }

    #[test]
    fn a_removed_column_waits_for_its_cards_then_shrinks() {
        let start = Instant::now();
        let mut motion = Motion::default();
        let columns = default_columns()[..4].to_vec();
        motion.watch(0, columns.iter(), false, start);
        let mut fewer = columns.clone();
        fewer.remove(1);
        motion.watch(0, fewer.iter(), false, start);
        let drawn = motion.drawn(0, fewer.iter().collect(), after(start, 0.5));
        assert_eq!(drawn.len(), 4);
        assert!(drawn[1].closing && drawn[1].grow == 1.0);
        let drawn = motion.drawn(0, fewer.iter().collect(), after(start, 0.8));
        assert!(drawn[1].grow < 1.0);
        motion.watch(0, fewer.iter(), false, after(start, 1.1));
        assert_eq!(grown(&motion, &fewer, after(start, 1.1)), [1.0; 3]);
    }

    #[test]
    fn renamed_and_reordered_columns_move_over() {
        let start = Instant::now();
        let mut motion = Motion::default();
        let columns = default_columns()[..3].to_vec();
        motion.watch(0, columns.iter(), false, start);
        let mut changed = columns.clone();
        changed.swap(0, 2);
        changed[1].name = "QA".to_owned();
        motion.watch(0, changed.iter(), false, start);
        let id = changed[1].id;
        assert_eq!(
            motion.renaming(0, id, start).map(|(old, _)| old),
            Some(columns[1].name.as_str())
        );
        let lanes: Vec<(u64, f32)> = changed.iter().map(|c| (c.id, 300.0)).collect();
        assert_eq!(motion.slides(0, &lanes, start), [600.0, 0.0, -600.0]);
        assert_eq!(motion.slides(0, &lanes, after(start, 1.0)), [0.0; 3]);
        assert!(motion.renaming(0, id, after(start, 1.0)).is_none());
    }
}
