//! How wide the project list, the board and the chat are in a window of a
//! given width. Nothing here draws; `ui` does.
//!
//! The board comes first. A side pane keeps the width the user dragged it
//! to only while the board still shows `KEEP_COLUMNS` whole columns; past
//! that it gets narrower, and when even its narrowest does not fit it
//! folds to a slim rail. The project list gives way before the chat.
//!
//! Example: at 1280 px the project list is a rail and the chat is about
//! 360 px, so the board shows three columns. At 1920 px both panes have
//! their normal width and the board shows four.

use crate::board::MIN_COLUMN;
use crate::style::sp;

/// The project list is never narrower or wider than these when open.
pub const SIDEBAR_MIN: f32 = 190.0;
pub const SIDEBAR_MAX: f32 = 440.0;
/// The chat is never narrower or wider than these when open.
pub const CHAT_MIN: f32 = 300.0;
pub const CHAT_MAX: f32 = 720.0;
/// A pane folded to a slim rail of icons.
pub const RAIL: f32 = 56.0;
/// The border between an open side pane and the board, which the user
/// drags to resize the pane.
pub const GRIP: f32 = 7.0;
/// The board keeps this many whole columns in sight before a side pane may
/// take more room.
pub const KEEP_COLUMNS: usize = 3;
/// The room around the boards, the same as in `ui`. The board view keeps it
/// on both sides, and once more on the right so the edge arrow does not
/// cover a card.
const PAD: f32 = sp::S20;

/// How one side pane shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pane {
    /// A slim strip of icons that opens the pane when clicked.
    Rail,
    /// The whole pane, this wide.
    Open(f32),
}

impl Pane {
    /// The room it takes, with its grip.
    pub fn room(self) -> f32 {
        match self {
            Pane::Rail => RAIL,
            Pane::Open(width) => width + GRIP,
        }
    }
}

/// What the user asked for: the widths they dragged the panes to, which
/// panes are shown, and which rail they clicked open ("peek") although the
/// window is narrow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wants {
    pub sidebar: f32,
    pub chat: f32,
    pub sidebar_open: bool,
    pub chat_open: bool,
    pub peek: [bool; 2],
}

impl From<&crate::model::State> for Wants {
    fn from(state: &crate::model::State) -> Self {
        Self {
            sidebar: state.sidebar,
            chat: state.chat,
            sidebar_open: state.sidebar_open,
            chat_open: state.chat_open,
            peek: [false, false],
        }
    }
}

/// How the two side panes show, and how wide each may be dragged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panes {
    pub sidebar: Pane,
    pub chat: Pane,
    /// The widest the project list may be dragged now.
    pub sidebar_most: f32,
    /// The widest the chat may be dragged now.
    pub chat_most: f32,
}

/// The room the board needs to show `columns` whole columns: the columns
/// with a line between each two, the frame, and the room around them.
pub fn room_for(columns: usize) -> f32 {
    columns as f32 * (MIN_COLUMN + 1.0) - 1.0 + 2.0 + 3.0 * PAD
}

/// How many whole columns a board view `room` wide shows at zoom 1.
#[cfg(test)]
pub fn columns_in(room: f32) -> usize {
    let view = room - 3.0 * PAD - 2.0;
    ((view + 1.0) / (MIN_COLUMN + 1.0)).floor().max(0.0) as usize
}

/// The panes for a window `window` wide. Without a window size (tests that
/// draw the screen with no window) each pane keeps its dragged width.
pub fn panes(window: Option<f32>, wants: Wants, previous: Option<Panes>) -> Panes {
    // Fold as soon as the third column would be clipped. Require a little
    // spare room to reopen, so resize events a pixel apart cannot flap.
    const REOPEN: f32 = 12.0;
    let folded = |pane| {
        if pane == Some(Pane::Rail) {
            REOPEN
        } else {
            0.0
        }
    };
    let sidebar_want = wants.sidebar.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
    let chat_want = wants.chat.clamp(CHAT_MIN, CHAT_MAX);
    let Some(window) = window else {
        return Panes {
            sidebar: Pane::Open(sidebar_want),
            chat: Pane::Open(chat_want),
            sidebar_most: SIDEBAR_MAX,
            chat_most: CHAT_MAX,
        };
    };
    let keep = room_for(KEEP_COLUMNS);
    // The project list gives way first, so it counts the chat at its
    // narrowest (or its whole width, when the user opened its rail).
    let chat_least = match (wants.chat_open, wants.peek[1]) {
        (false, _) => 0.0,
        (true, true) => chat_want + GRIP,
        (true, false) => CHAT_MIN + GRIP,
    };
    let sidebar_room = window - keep - chat_least - GRIP;
    // Even a manually opened rail needs room for the toolbar to close it.
    let peek_limit =
        |other: f32, min: f32, max: f32| (window - other - GRIP - 400.0).clamp(min, max);
    let (sidebar, sidebar_most) = if wants.peek[0] {
        let other = if wants.chat_open { RAIL } else { 0.0 };
        let most = peek_limit(other, SIDEBAR_MIN, SIDEBAR_MAX);
        (Pane::Open(sidebar_want.min(most)), most)
    } else if sidebar_room >= SIDEBAR_MIN + folded(previous.map(|p| p.sidebar)) {
        let most = sidebar_room.min(SIDEBAR_MAX);
        (Pane::Open(sidebar_want.min(most)), most)
    } else {
        (Pane::Rail, SIDEBAR_MIN)
    };
    let sidebar_takes = if wants.sidebar_open {
        sidebar.room()
    } else {
        0.0
    };
    let chat_room = window - sidebar_takes - GRIP - keep;
    // If the sidebar has already reopened, the chat has priority over it
    // and must also be open, even when it fits at exactly its minimum.
    let spare = if wants.sidebar_open && sidebar != Pane::Rail {
        0.0
    } else {
        folded(previous.map(|p| p.chat))
    };
    let (chat, chat_most) = if wants.peek[1] {
        let most = peek_limit(sidebar_takes, CHAT_MIN, CHAT_MAX);
        (Pane::Open(chat_want.min(most)), most)
    } else if chat_room >= CHAT_MIN + spare {
        let most = chat_room.min(CHAT_MAX);
        (Pane::Open(chat_want.min(most)), most)
    } else {
        (Pane::Rail, CHAT_MIN)
    };
    Panes {
        sidebar,
        chat,
        sidebar_most,
        chat_most,
    }
}

/// The room left for the board between the shown panes.
pub fn board_room(window: f32, wants: Wants, panes: Panes) -> f32 {
    let left = if wants.sidebar_open {
        panes.sidebar.room()
    } else {
        0.0
    };
    let right = if wants.chat_open {
        panes.chat.room()
    } else {
        0.0
    };
    window - left - right
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::State;

    /// Whole columns in sight with the saved widths of `state`.
    fn shown(window: f32, state: &State) -> (Panes, usize) {
        let wants = Wants::from(state);
        let panes = panes(Some(window), wants, None);
        (panes, columns_in(board_room(window, wants, panes)))
    }

    #[test]
    fn the_board_keeps_its_columns_at_common_window_sizes() {
        let state = State::default();
        for (window, least) in [(1280.0, 3), (1440.0, 3), (1920.0, 4)] {
            let (panes, columns) = shown(window, &state);
            assert!(
                columns >= least,
                "{window} px: {columns} columns with {panes:?}, want {least}"
            );
            // The chat stays readable at every one of these sizes.
            assert!(
                matches!(panes.chat, Pane::Open(w) if w >= CHAT_MIN),
                "{window} px: {panes:?}"
            );
        }
    }

    #[test]
    fn the_project_list_folds_to_a_rail_first() {
        let state = State::default();
        let (narrow, _) = shown(1280.0, &state);
        assert_eq!(narrow.sidebar, Pane::Rail);
        let (normal, _) = shown(1440.0, &state);
        assert_eq!(normal.sidebar, Pane::Open(state.sidebar));
        let (wide, _) = shown(1920.0, &state);
        assert_eq!(wide.sidebar, Pane::Open(state.sidebar));
        assert_eq!(wide.chat, Pane::Open(state.chat));
        // The smallest window the app allows: both panes are rails and the
        // board still shows three columns.
        let (least, columns) = shown(1100.0, &state);
        assert_eq!((least.sidebar, least.chat), (Pane::Rail, Pane::Rail));
        assert!(columns >= KEEP_COLUMNS);
    }

    #[test]
    fn a_closed_pane_gives_its_room_to_the_other() {
        let mut state = State::default();
        state.chat_open = false;
        let (panes, columns) = shown(1280.0, &state);
        assert_eq!(panes.sidebar, Pane::Open(state.sidebar));
        assert!(columns >= KEEP_COLUMNS);
    }

    #[test]
    fn a_clicked_rail_opens_at_its_dragged_width() {
        let state = State::default();
        let mut wants = Wants::from(&state);
        wants.peek = [false, true];
        let panes = panes(Some(1100.0), wants, None);
        assert_eq!(panes.chat, Pane::Open(state.chat));
    }

    #[test]
    fn a_wide_chat_gives_way_to_the_board_and_comes_back() {
        let mut state = State::default();
        state.chat = 600.0;
        let (normal, columns) = shown(1440.0, &state);
        assert!(columns >= KEEP_COLUMNS);
        let Pane::Open(width) = normal.chat else {
            panic!("the chat is open: {normal:?}");
        };
        assert!((CHAT_MIN..600.0).contains(&width));
        assert_eq!(normal.chat_most, width, "it cannot be dragged wider");
        // A big window shows the width the user chose.
        let (wide, _) = shown(2560.0, &state);
        assert_eq!(wide.chat, Pane::Open(600.0));
    }

    #[test]
    fn saved_widths_out_of_range_are_brought_back() {
        let mut state = State::default();
        for (saved, chat, sidebar) in [
            (0.0, CHAT_MIN, SIDEBAR_MIN),
            (f32::MAX, CHAT_MAX, SIDEBAR_MAX),
        ] {
            state.chat = saved;
            state.sidebar = saved;
            for window in [None, Some(2560.0)] {
                let fitted = panes(window, Wants::from(&state), None);
                assert_eq!(fitted.chat, Pane::Open(chat));
                assert_eq!(fitted.sidebar, Pane::Open(sidebar));
            }
            let (_, columns) = shown(1280.0, &state);
            assert!(columns >= KEEP_COLUMNS);
        }
    }

    #[test]
    fn old_saved_files_load_with_their_widths_or_the_defaults() {
        let old = include_str!("testdata/state-0.10.13.json");
        let state: State = serde_json::from_str(old).expect("old data loads");
        assert_eq!((state.sidebar, state.chat), (232.0, 372.0));
        let (panes, columns) = shown(1440.0, &state);
        assert!(columns >= KEEP_COLUMNS, "{panes:?}");
        // A file from before the widths were saved gets the defaults.
        let mut bare: serde_json::Value = serde_json::from_str(old).unwrap();
        let fields = bare.as_object_mut().unwrap();
        fields.remove("chat");
        fields.remove("sidebar");
        let state: State = serde_json::from_value(bare).expect("loads without widths");
        let fresh = State::default();
        assert_eq!((state.sidebar, state.chat), (fresh.sidebar, fresh.chat));
    }

    #[test]
    fn the_column_count_matches_the_room_it_needs() {
        for columns in 1..6 {
            assert_eq!(columns_in(room_for(columns)), columns);
            assert_eq!(columns_in(room_for(columns) - 1.0), columns - 1);
        }
    }
}
