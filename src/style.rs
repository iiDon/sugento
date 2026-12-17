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
}

/// The height of a square icon button and of a one-line control.
pub const CONTROL_H: f32 = 32.0;

/// Width of the project name field beside its Save button.
pub const PROJECT_NAME_W: f32 = 260.0;

/// The smallest text in the app.
pub const SMALL: f32 = text_size::CAPTION;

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

/// A quiet button: no fill until the pointer is on it.
pub fn ghost(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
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

/// A row in the project list: lights up under the mouse, and is tinted
/// when it is the one that is open.
pub fn nav(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = hovered(status);
        let fill = match (active, hover) {
            (true, true) => VIOLET.scale_alpha(0.24),
            (true, false) => VIOLET.scale_alpha(0.16),
            (false, true) => Color::WHITE.scale_alpha(0.06),
            (false, false) => Color::TRANSPARENT,
        };
        button::Style {
            background: Some(Background::Color(fill)),
            text_color: if active || hover { TEXT } else { MUTED },
            border: border(
                if active {
                    VIOLET.scale_alpha(0.35)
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
        ];
        for (surface, under) in surfaces {
            for (ink, over) in inks {
                let ratio = contrast(over, under);
                assert!(ratio >= 4.5, "{ink} on {surface}: {ratio:.2}:1");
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
}
