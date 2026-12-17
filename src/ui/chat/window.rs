//! Which rows to build: only those near the part of the chat on screen. The
//! others are each stood in for by empty space of their height.

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::time::Instant;

use super::filter::Filter;
use super::search::Search;
use super::text::Texts;

use crate::model::AgentId;

/// Names one thing in the chat's list, so that its height stays with it. The
/// numbers are entry ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// The row that hides the steps of a finished turn.
    Fold(u64),
    /// A run of steps, by its first.
    Steps(u64),
    Entry(u64),
    /// Mail the agent sent, by its mail id.
    Sent(u64),
    /// The lines under the messages, such as "Thinking".
    Below,
}

/// Rows are built this far past both edges of the screen.
pub const OVER: f32 = 600.0;
/// The words of messages are made this far past both edges: further than
/// rows are built, so that a row is never built before its words.
pub const MAKE: f32 = 2.0 * OVER;

/// What the app keeps for the new chat between frames.
pub struct View {
    /// How far the chat is scrolled up from its newest end.
    pub from_end: f32,
    /// How tall the chat is on screen.
    pub height: f32,
    /// The height each thing came out, once it was built.
    heights: HashMap<(AgentId, Key), f32>,
    /// The words of the shown messages, for selecting them.
    pub texts: Texts,
    /// The message a click on a quote went to, while it flashes.
    pub jump: Option<Jump>,
    /// Where the user is reading while scrolled up.
    pub reading: Option<Reading>,
    /// The messages the words were last made for.
    pub synced: Option<(u64, AgentId, u64, usize, u64)>,
    /// The part of the chat near the screen the words were last made for.
    pub made: Option<u64>,
    /// The conversation picked with a chip, for each chat that is narrowed.
    pub filters: HashMap<AgentId, Filter>,
    /// The room under the newest item, as the last drawing had it.
    pub under: Cell<f32>,
    /// The search bar over the chat (Ctrl+F) and what it found.
    pub search: Search,
    /// The chat the user scrolled up in, and its newest entry then: what
    /// arrived after it is what "Jump to latest" counts.
    pub away: Option<(AgentId, u64)>,
    /// The diffs of changed files the user opened (#97).
    pub diffs: super::diff::Opened,
}

/// The newest item when the user scrolled up, and how tall what is under it
/// was.
#[derive(Clone, Copy)]
pub struct Reading {
    pub agent: AgentId,
    pub mark: Key,
    pub under: f32,
    /// The newest entry then, to tell what the user wrote since.
    pub newest: u64,
}

#[derive(Clone, Copy)]
pub struct Jump {
    pub agent: AgentId,
    pub key: Key,
    pub until: Instant,
}

impl Default for View {
    fn default() -> Self {
        Self {
            from_end: 0.0,
            // Until the first scroll report: more than any window is tall.
            height: 2000.0,
            heights: HashMap::new(),
            texts: Texts::default(),
            jump: None,
            reading: None,
            synced: None,
            made: None,
            filters: HashMap::new(),
            under: Cell::new(0.0),
            search: Search::default(),
            away: None,
            diffs: Default::default(),
        }
    }
}

impl View {
    pub fn scrolled(&mut self, from_end: f32, height: f32) {
        // The user scrolled: where they read is somewhere else now.
        if (from_end - self.from_end).abs() > 0.5 {
            self.reading = None;
        }
        self.from_end = from_end;
        self.height = height;
    }

    pub fn measured(&mut self, agent: AgentId, key: Key, height: f32) {
        self.heights.insert((agent, key), height);
    }

    /// What this chat is narrowed to.
    pub fn filter_of(&self, agent: AgentId) -> &Filter {
        self.filters.get(&agent).unwrap_or(&Filter::All)
    }

    pub fn narrow(&mut self, agent: AgentId, filter: Filter) {
        if self.filter_of(agent) != &filter {
            self.texts.deselect();
        }
        if filter == Filter::All {
            self.filters.remove(&agent);
        } else {
            self.filters.insert(agent, filter);
        }
    }

    /// The user wrote: a conversation with another agent would hide it.
    pub fn show_mine(&mut self, agent: AgentId) {
        if matches!(self.filter_of(agent), Filter::With(_)) {
            self.narrow(agent, Filter::All);
        }
    }

    pub fn forget(&mut self, agent: AgentId, key: Key) {
        self.heights.remove(&(agent, key));
    }

    /// The jump in this chat that is still going on.
    pub fn jumping(&self, agent: AgentId) -> Option<Key> {
        let jump = self.jump.filter(|jump| jump.agent == agent)?;
        (Instant::now() < jump.until).then_some(jump.key)
    }

    pub fn height_of(&self, agent: AgentId, key: Key) -> Option<f32> {
        self.heights.get(&(agent, key)).copied()
    }

    /// Changes when a height is told: what is near the screen may have moved.
    pub fn measures(&self) -> (usize, i64) {
        (
            self.heights.len(),
            self.heights.values().sum::<f32>() as i64,
        )
    }
}

/// The items to build. `heights` are the items' heights from the oldest to the
/// newest, with `gap` between two. The screen is `view` tall and ends
/// `from_end` above the end of the list.
pub fn visible(heights: &[f32], gap: f32, from_end: f32, view: f32) -> Range<usize> {
    near(heights, gap, from_end, view, OVER)
}

/// The items within `over` of the screen.
pub fn near(heights: &[f32], gap: f32, from_end: f32, view: f32, over: f32) -> Range<usize> {
    // A scroll position left from a longer chat must not hide this one.
    let from_end = from_end.min(space(heights, gap) - view).max(0.0);
    let (low, high) = (from_end - over, from_end + view + over);
    let mut below = 0.0;
    let (mut start, mut end) = (0, 0);
    for (at, height) in heights.iter().enumerate().rev() {
        if below > high {
            break;
        }
        if below + height >= low {
            start = at;
            end = end.max(at + 1);
        }
        below += height + gap;
    }
    start..end
}

/// How tall these items are together.
fn space(heights: &[f32], gap: f32) -> f32 {
    heights.iter().sum::<f32>() + gap * heights.len().saturating_sub(1) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_items_near_the_screen_are_built() {
        let heights = [100.0; 100];
        // At the newest end: the screen and the room above it.
        assert_eq!(visible(&heights, 0.0, 0.0, 500.0), 88..100);
        // Scrolled up: room on both sides.
        assert_eq!(visible(&heights, 0.0, 5000.0, 500.0), 38..57);
        // Past the oldest end: the oldest are built.
        assert_eq!(visible(&heights, 0.0, 99_999.0, 500.0), 0..12);
    }

    #[test]
    fn short_and_empty_lists_and_tall_items() {
        assert_eq!(visible(&[], 14.0, 0.0, 500.0), 0..0);
        // A stale scroll position does not hide a chat that fits.
        assert_eq!(visible(&[50.0, 60.0], 14.0, 3000.0, 500.0), 0..2);
        // The screen is inside one tall item.
        let heights = [100.0, 5000.0, 100.0];
        assert_eq!(visible(&heights, 0.0, 2000.0, 500.0), 1..2);
        assert_eq!(space(&heights[..2], 14.0), 5114.0);
        assert_eq!(space(&[], 14.0), 0.0);
    }
}
