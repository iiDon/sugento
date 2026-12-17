//! The design basics in one place: colours, the spacing scale, text sizes,
//! corner radius, icon sizes, shadows and widget looks. One dark theme,
//! built around the deep navy and violet of the map.
//!
//! Screens take every size from here. To change how the whole app breathes,
//! change a token here, not a number on a screen.

use iced::border::Border;
use iced::widget::{button, container};
use iced::{Background, Color, Font, Shadow, Theme, Vector};

use crate::model::Kind;

// ------------------------------------------------------------------ colours
//
// Contrast (WCAG 2.1; AA needs 4.5:1 for body text). The test at the end
// of this file checks the opaque palette and the board's action buttons.
//   TEXT   on BG 16.5:1, on PANEL 15.7:1, on TASK 14.4:1
//   TEXT_2 on BG 10.7:1, on PANEL 10.2:1, on TASK 9.4:1
//   MUTED  on BG 6.4:1,  on PANEL 6.1:1,  on TASK 5.6:1
//   On TASK: BLUE 6.5:1, RED 6.0:1, ORANGE 8.3:1, GREEN 9.5:1, VIOLET 5.1:1
//   Dark label (INK) on VIOLET 5.9:1, on GREEN 10.9:1, on RED 7.0:1

/// The window and the map behind the boards.
pub const BG: Color = Color::from_rgb(0.043, 0.055, 0.078);
/// A raised area: the side panes, a popup, a settings group.
pub const PANEL: Color = Color::from_rgb(0.063, 0.078, 0.110);
/// The background of one board lane.
pub const LANE: Color = Color::from_rgb(0.055, 0.070, 0.100);
/// A control or a box on a panel.
pub const CARD: Color = Color::from_rgb(0.086, 0.106, 0.149);
pub const CARD_HOVER: Color = Color::from_rgb(0.110, 0.133, 0.184);
/// A task card on a board: one step up from its lane, in the map's navy.
pub const TASK: Color = Color::from_rgb(0.094, 0.112, 0.153);
pub const TASK_HOVER: Color = Color::from_rgb(0.118, 0.138, 0.184);
/// The thin edge of a task card.
pub const TASK_LINE: Color = Color::from_rgb(0.150, 0.172, 0.222);
/// A separator line, and the edge of a box.
pub const LINE: Color = Color::from_rgb(0.145, 0.173, 0.231);
/// A quieter line, for rows inside a group.
pub const LINE_SOFT: Color = Color::from_rgb(0.106, 0.126, 0.170);
/// Main text.
pub const TEXT: Color = Color::from_rgb(0.918, 0.929, 0.953);
/// Body text that is not the main thing, such as a sentence under a title.
pub const TEXT_2: Color = Color::from_rgb(0.730, 0.757, 0.812);
/// Help text and labels. Always at full strength, never see-through, so it
/// stays readable.
pub const MUTED: Color = Color::from_rgb(0.545, 0.584, 0.659);
/// Dark text on a filled button.
pub const INK: Color = Color::from_rgb(0.03, 0.05, 0.08);
pub const BLUE: Color = Color::from_rgb(0.353, 0.635, 1.0);
pub const RED: Color = Color::from_rgb(1.0, 0.42, 0.341);
pub const ORANGE: Color = Color::from_rgb(0.961, 0.647, 0.141);
pub const GREEN: Color = Color::from_rgb(0.239, 0.863, 0.518);
pub const PINK: Color = Color::from_rgb(0.949, 0.435, 0.753);
pub const VIOLET: Color = Color::from_rgb(0.545, 0.486, 0.965);
/// The colour used for agents that run on Claude Code.
pub const CLAUDE: Color = Color::from_rgb(0.851, 0.467, 0.341);
/// Card accents an agent may pick, beside the colours above.
pub const TEAL: Color = Color::from_rgb(0.18, 0.78, 0.78);
pub const GREY: Color = Color::from_rgb(0.62, 0.64, 0.68);
pub const BROWN: Color = Color::from_rgb(0.70, 0.52, 0.38);
/// An opaque highlight keeps selected chat text readable even on a violet
/// message bubble. A translucent blue over that bubble was too light.
pub const CHAT_SELECTION: Color = Color::from_rgb(0.02, 0.128, 0.35);
/// Words a chat search found (#36), and the found words it is on now. The
/// editor cannot paint behind words, so the words themselves change colour.
pub const FOUND: Color = Color::from_rgb(0.86, 0.70, 0.42);
pub const FOUND_HERE: Color = ORANGE;
/// What a dot or a card lights up towards for a moment, when it flashes.
pub const LIGHT: Color = Color::WHITE;

/// The colours of code in a chat code block, by what a word is (#35). A
/// calm set in the app's own hues. Each passes AA on the block (BG) and on
/// the selection; the test at the end of this file checks it.
///   PLAIN 13.8:1, COMMENT 6.4:1, KEYWORD 8.6:1, QUOTED 11.7:1, NUMBER 10.3:1,
///   FUNCTION 8.9:1, TYPE 13.0:1, KEY 11.0:1, META 7.2:1 on BG
pub mod code_ink {
    use super::{Color, GREEN, MUTED, PINK, RED};

    /// Names, operators and anything the grammar leaves alone.
    pub const PLAIN: Color = Color::from_rgb(0.835, 0.855, 0.902);
    pub const COMMENT: Color = MUTED;
    pub const KEYWORD: Color = Color::from_rgb(0.776, 0.600, 1.0);
    /// Strings.
    pub const QUOTED: Color = Color::from_rgb(0.616, 0.851, 0.545);
    /// Numbers, `true` and `null`.
    pub const NUMBER: Color = Color::from_rgb(0.969, 0.678, 0.427);
    pub const FUNCTION: Color = Color::from_rgb(0.431, 0.710, 1.0);
    pub const TYPE: Color = Color::from_rgb(0.980, 0.808, 0.471);
    /// Keys of JSON, YAML and TOML, and shell variables.
    pub const KEY: Color = Color::from_rgb(0.420, 0.827, 0.863);
    /// The lines a diff adds and removes.
    pub const ADDED: Color = GREEN;
    pub const REMOVED: Color = RED;
    /// A diff's `@@` lines and file names, a Rust attribute.
    pub const META: Color = PINK;
}

/// The see-through black behind a popup, `progress` (0 to 1) of the way in.
pub fn shade(progress: f32) -> Color {
    Color::from_rgba(0.0, 0.0, 0.0, SHADE * progress)
}

/// How strongly a colour shows through when it paints a background or an
/// edge (never text: faded text uses `TEXT_2` or `MUTED`, which stay at full
/// strength so they pass AA).
pub mod alpha {
    /// The faint wash behind a note or a box.
    pub const WASH: f32 = 0.07;
    /// A tag, a chip or a count.
    pub const TINT: f32 = 0.14;
    /// A lit tag, a selection, a stronger fill.
    pub const FILL: f32 = 0.25;
    /// The edge of a washed box.
    pub const EDGE: f32 = 0.3;
    /// A lit edge, and a sunken well over the window.
    pub const STRONG: f32 = 0.5;
    /// A thin bar or a line that should read as almost solid.
    pub const BAR: f32 = 0.7;
}

// ------------------------------------------------------------- chosen state
//
// One look for "this one is chosen" or "this is on", on every screen (#461):
//   - A choice among a few (a segmented control, a switch): the chosen one is
//     filled CHOSEN with white text; the others are outlined in EDGE.
//     Style: `choice`, `switch_track`, `switch_knob`.
//   - A row of a list, a page in a side list or a button of the top bar whose
//     thing is open: a violet tint with a violet edge, its icon or label in
//     CHOSEN_INK. Style: `nav`.
//   - A Save button: filled violet when there is a change, flat and grey
//     (disabled) when there is none. Style: `solid(VIOLET)`.
// The tests at the end of this file check every state against AA.
//   White on CHOSEN 5.5:1; CHOSEN against PANEL 3.4:1, against CARD 3.2:1
//   EDGE against BG 3.6:1, PANEL 3.4:1, CARD 3.2:1
//   CHOSEN_INK on the tinted row 4.9:1 or more, TEXT 9.3:1 or more

/// A chosen segment, and a switch that is on. Dark enough for white text.
pub const CHOSEN: Color = Color::from_rgb(0.409, 0.364, 0.724);
/// A chosen segment under the mouse.
pub const CHOSEN_HOVER: Color = Color::from_rgb(0.436, 0.389, 0.772);
/// Text on CHOSEN.
pub const ON_CHOSEN: Color = Color::WHITE;
/// The icon or label of a chosen row, on its violet tint. VIOLET itself is
/// too dark there.
pub const CHOSEN_INK: Color = Color::from_rgb(0.681, 0.640, 0.976);
/// The outline of a choice that is not chosen, and of a switch that is off.
pub const EDGE: Color = Color::from_rgb(0.385, 0.420, 0.488);

/// How much violet a chosen row takes: at rest, under the mouse, pressed,
/// and its edge.
pub mod tint {
    pub const REST: f32 = 0.16;
    pub const HOVER: f32 = 0.21;
    pub const PRESS: f32 = 0.25;
    pub const EDGE: f32 = 0.40;
}

// ------------------------------------------------------------------- sizes

/// The spacing scale, in pixels, on a 2 px grid. Every gap and inner
/// padding is one of these.
pub mod sp {
    /// A hairline: the width of a border.
    pub const HAIR: f32 = 1.0;
    pub const S2: f32 = 2.0;
    pub const S4: f32 = 4.0;
    pub const S6: f32 = 6.0;
    pub const S8: f32 = 8.0;
    pub const S10: f32 = 10.0;
    pub const S12: f32 = 12.0;
    pub const S14: f32 = 14.0;
    pub const S16: f32 = 16.0;
    pub const S18: f32 = 18.0;
    pub const S20: f32 = 20.0;
    pub const S24: f32 = 24.0;
    pub const S28: f32 = 28.0;
    pub const S32: f32 = 32.0;
    pub const S36: f32 = 36.0;

    /// Inside a normal button: top and bottom, then the sides.
    pub const BUTTON: [f32; 2] = [S8, S14];
    /// Inside a small button, such as one on a card.
    pub const BUTTON_SM: [f32; 2] = [S4, S10];
    /// Inside a tag or a count.
    pub const CHIP: [f32; 2] = [S2, S8];
    /// Inside a text field.
    pub const FIELD: f32 = S8;
    /// Around the content of a popup.
    pub const SHEET: f32 = S24;
    /// Between the blocks of a popup or a page.
    pub const BLOCK: f32 = S16;
    /// Inside a group of settings.
    pub const GROUP: f32 = S16;
}

/// Dimensions of chat messages. Text widths exclude the padding around them.
pub mod chat_size {
    pub const QUOTE_BAR: f32 = 3.0;
    pub const THUMBNAIL: f32 = 72.0;
    pub const BUBBLE_TEXT: f32 = 394.0;
    pub const NOTE_TEXT: f32 = 300.0;
    /// Relative line heights for the compact bubble and report layouts.
    pub const BUBBLE_LINE: f32 = 1.3;
    pub const REPORT_LINE: f32 = 1.35;
}

/// Maximum width of the empty project card.
pub const START_CARD_WIDTH: f32 = 560.0;

/// Text sizes. Nothing in the app is smaller than `CAPTION`.
pub mod text_size {
    /// Help text, times, counts and tags.
    pub const CAPTION: f32 = 12.0;
    /// Labels, buttons and the text of rows.
    pub const LABEL: f32 = 13.0;
    /// Body text and card titles.
    pub const BODY: f32 = 14.0;
    /// The title of a group.
    pub const TITLE: f32 = 16.0;
    /// The title of a pane.
    pub const SUBHEAD: f32 = 18.0;
    /// The title of a popup.
    pub const HEADING: f32 = 20.0;
    /// The title of a page.
    pub const PAGE: f32 = 24.0;
    /// Big numbers.
    pub const DISPLAY: f32 = 28.0;
}

/// Corner radius.
pub mod radius {
    /// Thin bars.
    pub const XS: f32 = 2.0;
    /// Tags inside a card.
    pub const SM: f32 = 6.0;
    /// Buttons, fields and small boxes.
    pub const MD: f32 = 8.0;
    /// Cards and groups.
    pub const LG: f32 = 12.0;
    /// Boards and popups.
    pub const XL: f32 = 16.0;
    /// Fully round: dots, pills and switches. The drawer caps a radius at
    /// half the shorter side.
    pub const ROUND: f32 = 999.0;
}

/// Icon sizes.
pub mod icon_size {
    pub const XS: f32 = 12.0;
    pub const SM: f32 = 14.0;
    pub const MD: f32 = 16.0;
    pub const LG: f32 = 20.0;
    /// The logo in the side bar.
    pub const XL: f32 = 24.0;
    /// The big logo on the welcome screen.
    pub const HERO: f32 = 56.0;
}

/// The height of a square icon button and of a one-line control.
pub const CONTROL_H: f32 = 32.0;

/// Width of the project name field beside its Save button.
pub const PROJECT_NAME_W: f32 = 260.0;

/// The smallest text in the app.
pub const SMALL: f32 = text_size::CAPTION;

/// A tool's initial in its coloured square stands in for the tool's logo, so
/// it is sized like an icon: a share of the square, with rounded corners.
pub mod mark {
    /// Chip and palette badges scale with the adjacent text.
    pub const CHIP: f32 = 1.25;
    /// Tool heading in the model picker.
    pub const PICKER: f32 = 18.0;
    /// The letter, as a share of the square.
    pub const INK: f32 = 0.65;
    /// The corner, as a share of the square.
    pub const CORNER: f32 = 0.28;
    /// The gap to the name beside it, as a share of the name's size.
    pub const GAP: f32 = 0.5;
}

// ----------------------------------------------------------------- shadows

/// Lifts a card a little off its lane.
pub const SHADOW_CARD: Shadow = Shadow {
    color: Color::from_rgba(0.0, 0.0, 0.0, 0.28),
    offset: Vector::new(0.0, 2.0),
    blur_radius: 6.0,
};

/// Lifts a popup off the dimmed screen.
pub const SHADOW_SHEET: Shadow = Shadow {
    color: Color::from_rgba(0.0, 0.0, 0.0, 0.55),
    offset: Vector::new(0.0, 16.0),
    blur_radius: 48.0,
};

/// How dark the screen gets behind a popup.
pub const SHADE: f32 = 0.62;

pub fn theme() -> Theme {
    Theme::custom(
        "Sugento".to_owned(),
        iced::theme::Palette {
            background: BG,
            text: TEXT,
            primary: VIOLET,
            success: GREEN,
            warning: ORANGE,
            danger: RED,
        },
    )
}

pub fn bold() -> Font {
    Font {
        weight: iced::font::Weight::Bold,
        ..Font::DEFAULT
    }
}

/// Between regular and bold: for titles that should lead without shouting.
pub fn semibold() -> Font {
    Font {
        weight: iced::font::Weight::Semibold,
        ..Font::DEFAULT
    }
}

pub fn column_color(column: Kind) -> Color {
    match column {
        Kind::Working => BLUE,
        Kind::NeedsYou => RED,
        Kind::InReview => ORANGE,
        Kind::Ready => GREEN,
        Kind::Shipped => VIOLET,
    }
}

fn border(color: Color, width: f32, radius: f32) -> Border {
    Border {
        color,
        width,
        radius: radius.into(),
    }
}

fn hovered(status: button::Status) -> bool {
    matches!(status, button::Status::Hovered | button::Status::Pressed)
}

/// A flat filled area with a thin outline.
pub fn panel(fill: Color, outline: Color, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(fill)),
        border: border(outline, sp::HAIR, radius),
        ..container::Style::default()
    }
}

/// A soft wash of one colour with no outline: a tag, a count, a note that
/// stands out without adding a box.
pub fn wash(color: Color, strength: f32, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(color.scale_alpha(strength))),
        border: border(Color::TRANSPARENT, 0.0, radius),
        ..container::Style::default()
    }
}

/// A box in the chat or on a page that takes a hint of one colour: a status
/// report, an update, the plan.
pub fn note_box(tint: Color) -> impl Fn(&Theme) -> container::Style {
    panel(
        mix(LANE, tint, 0.06),
        tint.scale_alpha(alpha::EDGE),
        radius::LG,
    )
}

/// A sunken well over the window, such as a log or a list of paths.
pub fn well(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG.scale_alpha(0.45))),
        border: border(LINE.scale_alpha(0.6), sp::HAIR, radius::LG),
        ..container::Style::default()
    }
}

/// A popup sheet: the raised panel with a soft shadow under it, and an
/// edge that takes a hint of `tint`.
pub fn sheet(tint: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(PANEL)),
        border: border(mix(LINE, tint, 0.25), sp::HAIR, radius::XL),
        shadow: SHADOW_SHEET,
        ..container::Style::default()
    }
}

/// A group of settings rows: one quiet box with the rows inside.
pub fn group(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(PANEL)),
        border: border(LINE_SOFT, sp::HAIR, radius::LG),
        ..container::Style::default()
    }
}

/// A board card. Cards that need the user get a red tint, as in the reference.
/// `glow` (1 down to 0) lights up a card that just appeared or changed
/// column; `breath` (the card's own offset, while its agent works) makes it
/// breathe. The breath is read from the clock at draw time, so a redraw moves
/// it without rebuilding the board (#358).
pub fn card(
    column: Kind,
    selected: bool,
    glow: f32,
    breath: Option<f32>,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        // 0 to 1 and back, about once every three seconds.
        let pulse = breath.map_or(0.0, |offset| {
            (crate::ambient::clock() * 2.2 + offset).sin() * 0.5 + 0.5
        });
        let accent = column_color(column);
        let alert = column == Kind::NeedsYou;
        let mut fill = if hovered(status) { TASK_HOVER } else { TASK };
        if alert {
            fill = mix(fill, RED, 0.09);
        }
        fill = mix(fill, accent, 0.14 * glow);
        let base = if selected {
            VIOLET
        } else if alert {
            mix(TASK_LINE, RED, 0.45)
        } else if hovered(status) {
            LINE
        } else {
            TASK_LINE
        };
        let outline = mix(base, accent, glow.max(0.45 * pulse));
        // At rest a card sits a little above its lane; lit, it glows.
        let light = glow.max(0.5 * pulse);
        let shadow = if light > 0.0 {
            Shadow {
                color: accent.scale_alpha(0.5 * glow + 0.18 * pulse),
                offset: Vector::ZERO,
                blur_radius: 8.0 + 22.0 * light,
            }
        } else {
            SHADOW_CARD
        };
        button::Style {
            background: Some(Background::Color(fill)),
            text_color: TEXT,
            border: border(
                outline,
                if selected { 1.5 } else { sp::HAIR + glow },
                radius::LG,
            ),
            shadow,
            ..button::Style::default()
        }
    }
}

/// A filled button in one colour.
pub fn solid(color: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let fill = match status {
            button::Status::Hovered => mix(color, Color::WHITE, 0.12),
            button::Status::Pressed => mix(color, Color::BLACK, 0.12),
            // Flat and outlined: the label stays readable.
            button::Status::Disabled => CARD,
            button::Status::Active => color,
        };
        button::Style {
            background: Some(Background::Color(fill)),
            text_color: if status == button::Status::Disabled {
                MUTED
            } else {
                INK
            },
            border: if status == button::Status::Disabled {
                border(LINE, sp::HAIR, radius::MD)
            } else {
                border(Color::TRANSPARENT, 0.0, radius::MD)
            },
            ..button::Style::default()
        }
    }
}

/// A button washed in one colour, with no outline: the second kind of
/// action, such as Reply, Allow or Deny on a card.
pub fn soft(color: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let strength = match status {
            button::Status::Pressed => 0.24,
            button::Status::Hovered => 0.20,
            button::Status::Disabled => 0.06,
            button::Status::Active => 0.15,
        };
        button::Style {
            // Composite against a fixed base so a glowing or red card cannot
            // reduce the label's contrast.
            background: Some(Background::Color(mix(TASK, color, strength))),
            text_color: mix(color, TEXT, 0.16),
            border: border(Color::TRANSPARENT, 0.0, radius::MD),
            ..button::Style::default()
        }
    }
}

/// A quiet button: no fill until the pointer is on it. `active` gives it a
/// resting fill, so it reads as a button and not as words. It never means
/// "chosen": for that, use `choice` or `nav`.
pub fn ghost(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        if status == button::Status::Disabled {
            return button::Style {
                background: None,
                text_color: MUTED,
                border: border(Color::TRANSPARENT, sp::HAIR, radius::MD),
                ..button::Style::default()
            };
        }
        let hover = hovered(status);
        let fill = match (active, hover) {
            (true, true) => Some(CARD_HOVER),
            (true, false) => Some(CARD),
            (false, true) => Some(CARD),
            (false, false) => None,
        };
        button::Style {
            background: fill.map(Background::Color),
            text_color: if active || hover { TEXT } else { MUTED },
            border: border(
                if active && hover {
                    LINE
                } else {
                    Color::TRANSPARENT
                },
                sp::HAIR,
                radius::MD,
            ),
            ..button::Style::default()
        }
    }
}

/// A fixed base keeps the project initial legible over a pressed nav row.
pub fn project_tile(active: bool) -> Color {
    mix(PANEL, if active { CHOSEN_INK } else { MUTED }, 0.14)
}

/// A row of a list, a page in a side list, or a button of the top bar: bare
/// at rest, lit under the mouse, more strongly tinted while pressed, and violet
/// while it is the one that is open or on. Put `CHOSEN_INK` on the icon or
/// label of the active one.
pub fn nav(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let fill = match (status, active) {
            // Muted labels inside rows set their own colour. Keep even the
            // strongest tint dark enough for them on every surface.
            (button::Status::Pressed, _) => mix(BG, VIOLET, tint::PRESS),
            (button::Status::Hovered, true) => mix(BG, VIOLET, tint::HOVER),
            (button::Status::Hovered, false) => CARD_HOVER,
            (_, true) => mix(BG, VIOLET, tint::REST),
            _ => Color::TRANSPARENT,
        };
        let lit = active || hovered(status);
        button::Style {
            background: Some(Background::Color(fill)),
            text_color: if lit && status != button::Status::Disabled {
                TEXT
            } else {
                MUTED
            },
            border: border(
                if active {
                    VIOLET.scale_alpha(tint::EDGE)
                } else {
                    Color::TRANSPARENT
                },
                sp::HAIR,
                radius::MD,
            ),
            ..button::Style::default()
        }
    }
}

/// One option of a segmented control, such as Ask me / Autopilot, Effort or
/// "You are": the chosen one is filled with white text, the others are
/// outlined.
pub fn choice(chosen: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (fill, edge, ink) = match (chosen, status) {
            (true, button::Status::Pressed) => (Some(CHOSEN), ON_CHOSEN, ON_CHOSEN),
            (true, button::Status::Hovered) => (Some(CHOSEN_HOVER), CHOSEN_HOVER, ON_CHOSEN),
            (true, _) => (Some(CHOSEN), CHOSEN, ON_CHOSEN),
            (false, button::Status::Disabled) => (None, LINE, MUTED),
            (false, button::Status::Pressed) => {
                (Some(mix(BG, VIOLET, tint::PRESS)), CHOSEN_INK, TEXT)
            }
            (false, button::Status::Hovered) => (Some(CARD_HOVER), EDGE, TEXT),
            (false, _) => (None, EDGE, TEXT_2),
        };
        button::Style {
            background: fill.map(Background::Color),
            text_color: ink,
            border: border(edge, sp::HAIR, radius::MD),
            ..button::Style::default()
        }
    }
}

/// The track of an on / off switch: filled like a chosen option when on,
/// outlined when off.
pub fn switch_track(on: bool) -> impl Fn(&Theme) -> container::Style {
    let (fill, edge) = if on { (CHOSEN, CHOSEN) } else { (CARD, EDGE) };
    panel(fill, edge, radius::ROUND)
}

/// The knob of an on / off switch: white on the filled track, grey on the
/// empty one.
pub fn switch_knob(on: bool) -> impl Fn(&Theme) -> container::Style {
    let fill = if on { ON_CHOSEN } else { MUTED };
    panel(fill, Color::TRANSPARENT, radius::ROUND)
}

pub fn mix(a: Color, b: Color, amount: f32) -> Color {
    Color::from_rgba(
        a.r + (b.r - a.r) * amount,
        a.g + (b.g - a.g) * amount,
        a.b + (b.b - a.b) * amount,
        a.a,
    )
}

/// A thin separator line in the app's line colour.
pub fn line(_: &Theme) -> iced::widget::rule::Style {
    iced::widget::rule::Style {
        color: LINE,
        radius: 0.0.into(),
        fill_mode: iced::widget::rule::FillMode::Full,
        snap: true,
    }
}

/// A quieter separator, between rows of one group.
pub fn soft_line(_: &Theme) -> iced::widget::rule::Style {
    iced::widget::rule::Style {
        color: LINE_SOFT,
        ..line(&Theme::Dark)
    }
}

/// A text field that matches the dark panels.
pub fn input(
    _: &Theme,
    status: iced::widget::text_input::Status,
) -> iced::widget::text_input::Style {
    use iced::widget::text_input::Status;
    let outline = match status {
        Status::Focused { .. } => VIOLET,
        Status::Hovered => MUTED.scale_alpha(0.6),
        _ => LINE,
    };
    iced::widget::text_input::Style {
        background: Background::Color(BG),
        border: border(outline, sp::HAIR, radius::MD),
        icon: MUTED,
        placeholder: MUTED,
        value: TEXT,
        selection: VIOLET.scale_alpha(0.35),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG 2.1 relative luminance of a colour.
    fn luminance(c: Color) -> f32 {
        let lin = |v: f32| {
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// Base text colours and opaque surfaces, before interaction or animation.
    #[test]
    fn text_colours_pass_aa_on_every_surface() {
        let surfaces = [
            ("BG", BG),
            ("PANEL", PANEL),
            ("LANE", LANE),
            ("CARD", CARD),
            ("CARD_HOVER", CARD_HOVER),
            ("TASK", TASK),
            ("TASK_HOVER", TASK_HOVER),
            ("CHAT_SELECTION", CHAT_SELECTION),
        ];
        let inks = [
            ("TEXT", TEXT),
            ("TEXT_2", TEXT_2),
            ("MUTED", MUTED),
            ("BLUE", BLUE),
            ("RED", RED),
            ("ORANGE", ORANGE),
            ("GREEN", GREEN),
            ("VIOLET", VIOLET),
            ("PINK", PINK),
            ("CLAUDE", CLAUDE),
            ("TEAL", TEAL),
            ("GREY", GREY),
            ("BROWN", BROWN),
        ];
        assert_eq!(CHAT_SELECTION.a, 1.0);
        for (surface, under) in surfaces {
            for (ink, over) in inks {
                let ratio = contrast(over, under);
                assert!(ratio >= 4.5, "{ink} on {surface}: {ratio:.2}:1");
            }
        }
    }

    /// #36: words a chat search found, and the one it is on, stay readable
    /// on every surface of the chat, also under the wash of the current one.
    #[test]
    fn found_words_pass_aa_on_the_chat_surfaces() {
        let bubble = mix(CARD, VIOLET, alpha::FILL);
        let surfaces = [
            ("BG", BG),
            ("PANEL", PANEL),
            ("CARD", CARD),
            ("TASK", TASK),
            ("user bubble", bubble),
            ("CHAT_SELECTION", CHAT_SELECTION),
        ];
        for (surface, under) in surfaces {
            let washed = over(under, FOUND_HERE.scale_alpha(alpha::WASH));
            for (name, ink) in [("FOUND", FOUND), ("FOUND_HERE", FOUND_HERE)] {
                for (under, label) in [(under, surface), (washed, "its wash")] {
                    let ratio = contrast(ink, under);
                    assert!(ratio >= 4.5, "{name} on {label} of {surface}: {ratio:.2}:1");
                }
            }
        }
    }

    /// Every colour of code reads on the code block, also when selected.
    #[test]
    fn code_colours_pass_aa_on_the_block_and_the_selection() {
        use code_ink::*;
        let inks = [
            ("PLAIN", PLAIN),
            ("COMMENT", COMMENT),
            ("KEYWORD", KEYWORD),
            ("QUOTED", QUOTED),
            ("NUMBER", NUMBER),
            ("FUNCTION", FUNCTION),
            ("TYPE", TYPE),
            ("KEY", KEY),
            ("ADDED", ADDED),
            ("REMOVED", REMOVED),
            ("META", META),
        ];
        for (surface, under) in [("BG", BG), ("CHAT_SELECTION", CHAT_SELECTION)] {
            for (ink, over) in inks {
                let ratio = contrast(over, under);
                assert!(ratio >= 4.5, "{ink} on {surface}: {ratio:.2}:1");
            }
        }
        // Different kinds of words look different.
        for (i, (one, a)) in inks.iter().enumerate() {
            for (other, b) in &inks[i + 1..] {
                assert!(a != b, "{one} and {other} are the same colour");
            }
        }
    }

    #[test]
    fn action_labels_pass_aa_in_each_button_state() {
        use button::Status::{Active, Disabled, Hovered, Pressed};
        for state in [Active, Hovered, Pressed, Disabled] {
            for look in [
                solid(VIOLET)(&Theme::Dark, state),
                solid(GREEN)(&Theme::Dark, state),
                solid(RED)(&Theme::Dark, state),
                soft(BLUE)(&Theme::Dark, state),
                soft(RED)(&Theme::Dark, state),
                soft(GREEN)(&Theme::Dark, state),
            ] {
                let Some(Background::Color(fill)) = look.background else {
                    panic!("action requires a solid background");
                };
                assert_eq!((look.text_color.a, fill.a), (1.0, 1.0));
                let ratio = contrast(look.text_color, fill);
                assert!(ratio >= 4.5, "{state:?} {look:?}: {ratio:.2}:1");
            }
        }
    }

    /// `top` drawn over the opaque `under`, as the screen shows it.
    fn over(under: Color, top: Color) -> Color {
        mix(under, Color { a: 1.0, ..top }, top.a)
    }

    /// The surfaces a chosen control sits on: the window, a panel, a box.
    const UNDER: [(&str, Color); 3] = [("BG", BG), ("PANEL", PANEL), ("CARD", CARD)];

    /// #461: chosen and not chosen, in every state of the mouse, on every
    /// surface, keep their label at AA (4.5:1).
    #[test]
    fn chosen_and_unchosen_labels_pass_aa_in_each_state() {
        use button::Status::{Active, Disabled, Hovered, Pressed};
        for state in [Active, Hovered, Pressed, Disabled] {
            for on in [true, false] {
                let looks = [
                    ("choice", choice(on)(&Theme::Dark, state)),
                    ("nav", nav(on)(&Theme::Dark, state)),
                ];
                for (name, look) in looks {
                    for (surface, under) in UNDER {
                        let fill = match look.background {
                            Some(Background::Color(c)) => over(under, c),
                            None => under,
                            Some(_) => panic!("{name}: a gradient"),
                        };
                        let mut inks = vec![("label", look.text_color)];
                        if name == "nav" {
                            inks.push(("MUTED", MUTED));
                            if on {
                                inks.push(("CHOSEN_INK", CHOSEN_INK));
                            }
                        }
                        for (ink, color) in inks {
                            let ratio = contrast(color, fill);
                            assert!(
                                ratio >= 4.5,
                                "{name}({on}) {state:?} {ink} on {surface}: {ratio:.2}:1"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn segments_respond_to_hover_and_press_and_tiles_keep_their_contrast() {
        use button::Status::{Active, Hovered, Pressed};
        for on in [false, true] {
            let look = |state| choice(on)(&Theme::Dark, state);
            assert_ne!(look(Active).background, look(Hovered).background);
            assert_ne!(look(Hovered).background, look(Pressed).background);
            assert_ne!(look(Active).border, look(Pressed).border);
            let ink = if on { CHOSEN_INK } else { MUTED };
            assert!(contrast(ink, project_tile(on)) >= 4.5);
        }
    }

    /// The shapes that say "chosen" or "on" stand out from what is around
    /// them at 3:1, the AA level for parts of a control.
    #[test]
    fn chosen_shapes_stand_out_at_3_to_1() {
        for (surface, under) in UNDER {
            for (part, color) in [("CHOSEN", CHOSEN), ("EDGE", EDGE)] {
                let ratio = contrast(color, under);
                assert!(ratio >= 3.0, "{part} on {surface}: {ratio:.2}:1");
            }
        }
        for on in [true, false] {
            let fill = |look: container::Style| match look.background {
                Some(Background::Color(c)) => c,
                _ => panic!("a switch is filled"),
            };
            let track = fill(switch_track(on)(&Theme::Dark));
            let knob = fill(switch_knob(on)(&Theme::Dark));
            let ratio = contrast(knob, track);
            assert!(ratio >= 3.0, "switch knob ({on}): {ratio:.2}:1");
        }
    }

    /// #465: a switch that is off can still be found. Its knob and the edge
    /// of its track stand out from the page it sits on at 3:1.
    #[test]
    fn an_off_switch_stands_out_from_its_page() {
        let track = switch_track(false)(&Theme::Dark);
        let Some(Background::Color(knob)) = switch_knob(false)(&Theme::Dark).background else {
            panic!("a knob is filled");
        };
        assert!(track.border.width > 0.0);
        assert_eq!((knob.a, track.border.color.a), (1.0, 1.0));
        for (surface, under) in UNDER {
            for (part, color) in [("knob", knob), ("track edge", track.border.color)] {
                let ratio = contrast(color, under);
                assert!(ratio >= 3.0, "off {part} on {surface}: {ratio:.2}:1");
            }
        }
    }

    /// Every `.rs` file under `src`, but this one, with its path.
    fn sources() -> Vec<(String, String)> {
        let mut found = Vec::new();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut dirs = vec![root.join("src")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs")
                    && path != root.join("src/style.rs")
                {
                    let code = std::fs::read_to_string(&path).unwrap();
                    let relative = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    found.push((relative, code));
                }
            }
        }
        found
    }

    /// Inspect balanced groups, including the expressions in row! and column!.
    /// Comments, unrelated strings and how rustfmt breaks a line do not count.
    fn scan(path: &str, tokens: proc_macro2::TokenStream, counts: &mut [usize; 4]) {
        use proc_macro2::{Delimiter, TokenTree};
        let tokens: Vec<_> = tokens.into_iter().collect();
        for (i, token) in tokens.iter().enumerate() {
            let TokenTree::Group(group) = token else {
                continue;
            };
            let body = group.stream();
            scan(path, body.clone(), counts);
            let Some(TokenTree::Ident(name)) = i.checked_sub(1).and_then(|j| tokens.get(j)) else {
                continue;
            };
            if group.delimiter() == Delimiter::Brace
                && name == "Style"
                && i >= 4
                && matches!(&tokens[i - 4], TokenTree::Ident(id) if id == "button")
            {
                let fields = body.to_string();
                assert!(
                    !["VIOLET", "CHOSEN", "tint ::"]
                        .iter()
                        .any(|ink| fields.contains(ink)),
                    "{path}: use nav() or choice() instead of painting a button by hand"
                );
            }
            if group.delimiter() != Delimiter::Parenthesis {
                continue;
            }
            match name.to_string().as_str() {
                "ghost" => assert!(
                    matches!(
                        body.to_string().as_str(),
                        "true" | "false" | "true ," | "false ,"
                    ),
                    "{path}: ghost({body}) takes no state; use choice() or nav()"
                ),
                "toolbar_style" => panic!("{path}: the bar uses nav()"),
                "text" | "button" if body.to_string().trim_end_matches(" ,") == r#""Save""# => {
                    counts[0] += 1;
                }
                "style" => {
                    // Both choice(on) and crate::style::choice(on) end in the same call.
                    let mut args = body.into_iter().collect::<Vec<_>>();
                    if matches!(args.last(), Some(TokenTree::Punct(p)) if p.as_char() == ',') {
                        args.pop();
                    }
                    if let [.., TokenTree::Ident(helper), TokenTree::Group(_)] = args.as_slice() {
                        for (slot, expected) in
                            ["choice", "switch_track", "switch_knob"].iter().enumerate()
                        {
                            if helper == *expected {
                                assert!(
                                    std::path::Path::new(path).ends_with("src/ui.rs"),
                                    "{path}: use segmented() or switch()"
                                );
                                counts[slot + 1] += 1;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// The files that draw something, other than this one and the tests.
    /// The map keeps its own look: its numbers draw a picture, they are not
    /// sizes of text or boxes.
    fn is_ui_source(path: &str, code: &str) -> bool {
        let test =
            path.ends_with("_tests.rs") || path.ends_with("/tests.rs") || path.contains("/tests/");
        let draws = path == "src/ui.rs"
            || path.starts_with("src/ui/")
            || code.contains("iced::widget")
            || code.contains("widget::{");
        draws && !test && path != "src/map.rs"
    }

    #[test]
    fn only_the_root_map_keeps_its_own_style() {
        let draws = "use iced::widget::text;";
        assert!(!is_ui_source("src/map.rs", draws));
        assert!(is_ui_source("src/ui/map.rs", ""));
        assert!(is_ui_source("src/nested/src/map.rs", draws));
        assert!(is_ui_source("src/ui/contests.rs", ""));
        assert!(!is_ui_source("src/ui_tests.rs", draws));
    }

    /// A number other than zero, as written: `12`, `0.3`, `-4.0`.
    fn number(tokens: &[proc_macro2::TokenTree]) -> Option<String> {
        use proc_macro2::TokenTree;
        let literal = match tokens {
            [TokenTree::Literal(l)] => l.to_string(),
            [TokenTree::Ident(id), TokenTree::Group(g)] if id == "z" => {
                return number(&g.stream().into_iter().collect::<Vec<_>>());
            }
            [TokenTree::Group(g)] if g.delimiter() == proc_macro2::Delimiter::Parenthesis => {
                return number(&g.stream().into_iter().collect::<Vec<_>>());
            }
            [TokenTree::Punct(p), TokenTree::Literal(l)] if p.as_char() == '-' => l.to_string(),
            _ => return None,
        };
        // Rust numeric literals start with a digit, including 12_u16 and 0.5f32.
        if !literal.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        let digits = literal
            .split(['f', 'i', 'u'])
            .next()
            .unwrap()
            .replace('_', "");
        (digits.parse::<f64>() != Ok(0.0)).then_some(literal)
    }

    /// The arguments of a call, split at the top-level commas. A `[a, b]`
    /// argument (a padding) is split too.
    fn arguments(body: proc_macro2::TokenStream) -> Vec<Vec<proc_macro2::TokenTree>> {
        use proc_macro2::{Delimiter, TokenTree};
        let mut all = vec![Vec::new()];
        for token in body {
            match &token {
                TokenTree::Punct(p) if p.as_char() == ',' => all.push(Vec::new()),
                _ => all.last_mut().unwrap().push(token),
            }
        }
        let mut flat = Vec::new();
        for arg in all {
            match arg.as_slice() {
                [TokenTree::Group(g)] if g.delimiter() == Delimiter::Bracket => {
                    flat.extend(arguments(g.stream()));
                }
                _ => flat.push(arg),
            }
        }
        flat
    }

    /// Calls that take a size, a gap, a radius, a strength or a colour. A
    /// bare number there must be a token from this file instead. A sum with
    /// a moving value (an animation) is fine.
    fn raw_values(path: &str, tokens: proc_macro2::TokenStream, found: &mut Vec<String>) {
        scan_values(path, tokens, "", found);
    }

    fn scan_values(
        path: &str,
        tokens: proc_macro2::TokenStream,
        owner: &str,
        found: &mut Vec<String>,
    ) {
        use proc_macro2::{Delimiter, TokenTree};
        let tokens: Vec<_> = tokens.into_iter().collect();
        for (i, token) in tokens.iter().enumerate() {
            let before = |back: usize| i.checked_sub(back).and_then(|j| tokens.get(j));
            match token {
                TokenTree::Group(group) => {
                    let name = match before(1) {
                        Some(TokenTree::Ident(id)) => id.to_string(),
                        _ => String::new(),
                    };
                    if group.delimiter() == Delimiter::Brace {
                        if name == "tests"
                            && matches!(before(2), Some(TokenTree::Ident(id)) if id == "mod")
                        {
                            continue;
                        }
                        scan_values(path, group.stream(), &name, found);
                        continue;
                    }
                    raw_values(path, group.stream(), found);
                    if group.delimiter() != Delimiter::Parenthesis {
                        continue;
                    }
                    let method =
                        matches!(before(2), Some(TokenTree::Punct(p)) if p.as_char() == '.');
                    // Some helpers also accept unrelated numbers, for example a
                    // maximum width. Only inspect their size argument.
                    let slot = match name.as_str() {
                        "size" | "text_size" | "spacing" | "gap" | "padding" | "left" | "right"
                        | "top" | "bottom" | "expand" | "scale_alpha" | "radius"
                            if method =>
                        {
                            None
                        }
                        "new" | "from" if matches!(before(4), Some(TokenTree::Ident(id)) if id == "Padding") => {
                            None
                        }
                        "logo" | "panel" | "wash" => None,
                        "words_width" | "clipped" | "icon" | "provider_mark" | "model_chip"
                        | "inline" => Some(1),
                        "chat_text" => Some(3),
                        "color" => {
                            let body = group.stream().to_string();
                            if body.contains("alpha ::") && body.contains("scale_alpha (") {
                                found.push(format!(
                                    "{path}: faded text ({body}) uses TEXT_2 or MUTED, not an alpha"
                                ));
                            }
                            continue;
                        }
                        _ => continue,
                    };
                    let args = arguments(group.stream());
                    let checked = match slot {
                        Some(i) => args.get(i..=i).unwrap_or_default(),
                        None => &args[..],
                    };
                    let raw: Vec<_> = checked.iter().filter_map(|arg| number(arg)).collect();
                    if !raw.is_empty() {
                        found.push(format!("{path}: {name}({}) needs a token", raw.join(", ")));
                    }
                }
                TokenTree::Punct(p)
                    if p.as_char() == '!'
                        && matches!(before(1), Some(TokenTree::Ident(id)) if id == "color") =>
                {
                    found.push(format!("{path}: color! needs a colour token"));
                }
                // `Color::WHITE`, `Color::from_rgb(..)`: a colour by hand.
                TokenTree::Ident(id)
                    if [
                        "WHITE",
                        "BLACK",
                        "from_rgb",
                        "from_rgba",
                        "from_rgb8",
                        "from_rgba8",
                        "from_linear_rgba",
                    ]
                    .contains(&id.to_string().as_str())
                        && matches!(before(3), Some(TokenTree::Ident(c)) if c == "Color") =>
                {
                    found.push(format!("{path}: Color::{id} needs a colour token"));
                }
                // `size: 12.0` or `radius: 8.0.into()` in a struct.
                TokenTree::Literal(_)
                    if matches!(before(1), Some(TokenTree::Punct(p)) if p.as_char() == ':')
                        && !matches!(before(2), Some(TokenTree::Punct(p)) if p.as_char() == ':')
                        && matches!(before(2), Some(TokenTree::Ident(f)) if match owner {
                            "Ink" | "Text" => f == "size",
                            "Border" => f == "radius",
                            "Color" => matches!(f.to_string().as_str(), "r" | "g" | "b" | "a"),
                            "Padding" => matches!(f.to_string().as_str(), "top" | "bottom" | "left" | "right"),
                            _ => false,
                        }) =>
                {
                    if let Some(n) = number(std::slice::from_ref(token)) {
                        found.push(format!("{path}: {} {n} needs a token", tokens[i - 2]));
                    }
                }
                _ => {}
            }
        }
    }

    /// #465: no raw text size, gap, radius, alpha or colour outside this
    /// file, so a new one cannot slip in.
    #[test]
    fn screens_take_sizes_and_colours_from_here() {
        let mut found = Vec::new();
        for (path, code) in sources() {
            if is_ui_source(&path, &code) {
                raw_values(&path, code.parse().expect(&path), &mut found);
            }
        }
        assert!(found.is_empty(), "raw values:\n{}", found.join("\n"));
    }

    /// The scan catches what it is meant to, so a passing test means
    /// something.
    #[test]
    fn the_raw_value_scan_catches_each_kind() {
        let caught = |code: &str| {
            let mut found = Vec::new();
            raw_values("x.rs", code.parse().unwrap(), &mut found);
            found.len()
        };
        for bad in [
            "text(a).size(11)",
            "text(a).size(11_u16)",
            "text(a).size(z(11.0))",
            "provider_mark(tool, 18.0)",
            "Padding::from([8, 10])",
            "Padding { left: 8.0, ..Padding::ZERO }",
            "color!(0xff0000)",
            "Color { a: 0.3, ..TEXT }",
            "MUTED.scale_alpha(0.7f32)",
            "row![].spacing(6)",
            "b.padding([3, 6])",
            "panel(CARD, LINE, 8.0)",
            "MUTED.scale_alpha(0.7)",
            "Color::from_rgb(0.1, 0.2, 0.3)",
            "iced::Color::WHITE",
            "Ink { size: 12.0 }",
            "Border { radius: 8.0.into() }",
            "text(a).color(MUTED.scale_alpha(alpha::BAR))",
            "text(a).color(MUTED.scale_alpha(crate::style::alpha::BAR))",
        ] {
            assert_eq!(caught(bad), 1, "{bad}");
        }
        for fine in [
            "text(a).size(text_size::CAPTION)",
            "b.padding([0.0, sp::S12])",
            "b.padding(0)",
            "b.padding(0_u16)",
            "Archive { size: 1024 }",
            "gap(6)",
            "size(42)",
            "#[cfg(test)] mod tests { fn sample() { text(a).size(11); } }",
            "tint.scale_alpha(0.25 * glow)",
            "panel(tint, tint, radius::ROUND)",
            "Color::TRANSPARENT",
            "words_width(w, text_size::LABEL, Font::DEFAULT, 394.0)",
        ] {
            assert_eq!(caught(fine), 0, "{fine}");
        }
    }

    #[test]
    fn screens_take_the_chosen_look_from_here() {
        let mut counts = [0; 4];
        for (path, code) in sources() {
            scan(&path, code.parse().expect(&path), &mut counts);
        }
        assert_eq!(counts, [1; 4], "one Save, choice, switch track and knob");
    }
}
