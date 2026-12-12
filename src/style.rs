//! Colours and widget looks. One dark theme, close to the reference board.

use iced::border::Border;
use iced::widget::{button, container};
use iced::{Background, Color, Font, Theme, font};

use crate::model::Kind;

pub const BG: Color = Color::from_rgb(0.043, 0.055, 0.078);
pub const PANEL: Color = Color::from_rgb(0.063, 0.078, 0.110);
/// The background of one board lane.
pub const LANE: Color = Color::from_rgb(0.055, 0.070, 0.100);
pub const CARD: Color = Color::from_rgb(0.086, 0.106, 0.149);
pub const CARD_HOVER: Color = Color::from_rgb(0.110, 0.133, 0.184);
/// A task card on a board: a flat, neutral dark grey.
pub const TASK: Color = Color::from_rgb(0.112, 0.114, 0.122);
pub const TASK_HOVER: Color = Color::from_rgb(0.140, 0.142, 0.152);
/// The thin edge of a task card.
pub const TASK_LINE: Color = Color::from_rgb(0.185, 0.188, 0.204);
pub const LINE: Color = Color::from_rgb(0.145, 0.173, 0.231);
pub const TEXT: Color = Color::from_rgb(0.918, 0.929, 0.953);
pub const MUTED: Color = Color::from_rgb(0.545, 0.584, 0.659);
pub const BLUE: Color = Color::from_rgb(0.353, 0.635, 1.0);
pub const RED: Color = Color::from_rgb(1.0, 0.42, 0.341);
pub const ORANGE: Color = Color::from_rgb(0.961, 0.647, 0.141);
pub const GREEN: Color = Color::from_rgb(0.239, 0.863, 0.518);
pub const PINK: Color = Color::from_rgb(0.949, 0.435, 0.753);
pub const VIOLET: Color = Color::from_rgb(0.545, 0.486, 0.965);
/// The colour used for agents that run on Claude Code.
pub const CLAUDE: Color = Color::from_rgb(0.851, 0.467, 0.341);

/// The smallest text in the app. Help text is `MUTED` at full strength,
/// never see-through, so it stays readable.
pub const SMALL: f32 = 12.0;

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
        weight: font::Weight::Bold,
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

/// A flat filled area with a thin outline.
pub fn panel(fill: Color, outline: Color, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(fill)),
        border: border(outline, 1.0, radius),
        ..container::Style::default()
    }
}

/// A board card. Cards that need the user get a red tint, as in the reference.
/// `glow` (1 down to 0) lights up a card that just appeared or changed
/// column; `pulse` (0 to 1 and back) makes a card breathe while its agent works.
pub fn card(
    column: Kind,
    selected: bool,
    glow: f32,
    pulse: f32,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let accent = column_color(column);
        let alert = column == Kind::NeedsYou;
        let mut fill = if matches!(status, button::Status::Hovered | button::Status::Pressed) {
            TASK_HOVER
        } else {
            TASK
        };
        if alert {
            fill = mix(fill, RED, 0.13);
        }
        fill = mix(fill, accent, 0.14 * glow);
        let base = if selected {
            VIOLET
        } else if alert {
            mix(TASK_LINE, RED, 0.55)
        } else {
            TASK_LINE
        };
        let outline = mix(base, accent, glow.max(0.45 * pulse));
        button::Style {
            background: Some(Background::Color(fill)),
            text_color: TEXT,
            border: border(outline, if selected { 1.5 } else { 1.0 + glow }, 14.0),
            shadow: iced::Shadow {
                color: accent.scale_alpha(0.5 * glow + 0.18 * pulse),
                offset: iced::Vector::ZERO,
                blur_radius: 8.0 + 22.0 * glow.max(0.5 * pulse),
            },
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
                Color::from_rgb(0.03, 0.05, 0.08)
            },
            border: if status == button::Status::Disabled {
                border(LINE, 1.0, 8.0)
            } else {
                border(Color::TRANSPARENT, 0.0, 8.0)
            },
            ..button::Style::default()
        }
    }
}

/// A quiet button: no fill until the pointer is on it.
pub fn ghost(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let fill = if active {
            Some(CARD_HOVER)
        } else if hover {
            Some(CARD)
        } else {
            None
        };
        button::Style {
            background: fill.map(Background::Color),
            text_color: if active || hover { TEXT } else { MUTED },
            border: border(if active { LINE } else { Color::TRANSPARENT }, 1.0, 8.0),
            ..button::Style::default()
        }
    }
}

/// A row in the project list: lights up under the mouse, and is tinted
/// when it is the one that is open.
pub fn nav(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let fill = match (active, hover) {
            (true, true) => VIOLET.scale_alpha(0.24),
            (true, false) => VIOLET.scale_alpha(0.16),
            (false, true) => Color::WHITE.scale_alpha(0.07),
            (false, false) => Color::TRANSPARENT,
        };
        button::Style {
            background: Some(Background::Color(fill)),
            text_color: if active || hover { TEXT } else { MUTED },
            border: border(
                if active {
                    VIOLET.scale_alpha(0.45)
                } else if hover {
                    Color::WHITE.scale_alpha(0.08)
                } else {
                    Color::TRANSPARENT
                },
                1.0,
                9.0,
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
        border: border(outline, 1.0, 10.0),
        icon: MUTED,
        placeholder: MUTED.scale_alpha(0.7),
        value: TEXT,
        selection: VIOLET.scale_alpha(0.35),
    }
}
