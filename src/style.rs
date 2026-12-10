//! Colours and widget looks. One dark theme, close to the reference board.

use iced::border::Border;
use iced::widget::{button, container};
use iced::{Background, Color, Font, Theme, font};

use crate::model::Column;

pub const BG: Color = Color::from_rgb(0.043, 0.055, 0.078);
pub const PANEL: Color = Color::from_rgb(0.063, 0.078, 0.110);
/// The background of one board lane.
pub const LANE: Color = Color::from_rgb(0.055, 0.070, 0.100);
pub const CARD: Color = Color::from_rgb(0.086, 0.106, 0.149);
pub const CARD_HOVER: Color = Color::from_rgb(0.110, 0.133, 0.184);
pub const LINE: Color = Color::from_rgb(0.145, 0.173, 0.231);
pub const TEXT: Color = Color::from_rgb(0.918, 0.929, 0.953);
pub const MUTED: Color = Color::from_rgb(0.545, 0.584, 0.659);
pub const BLUE: Color = Color::from_rgb(0.353, 0.635, 1.0);
pub const RED: Color = Color::from_rgb(1.0, 0.42, 0.341);
pub const ORANGE: Color = Color::from_rgb(0.961, 0.647, 0.141);
pub const GREEN: Color = Color::from_rgb(0.239, 0.863, 0.518);
pub const VIOLET: Color = Color::from_rgb(0.545, 0.486, 0.965);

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

pub fn column_color(column: Column) -> Color {
    match column {
        Column::Working => BLUE,
        Column::NeedsYou => RED,
        Column::InReview => ORANGE,
        Column::Ready => GREEN,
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
pub fn card(column: Column, selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let alert = column == Column::NeedsYou;
        let mut fill = if matches!(status, button::Status::Hovered | button::Status::Pressed) {
            CARD_HOVER
        } else {
            CARD
        };
        if alert {
            fill = mix(fill, RED, 0.08);
        }
        let outline = if selected {
            VIOLET
        } else if alert {
            RED.scale_alpha(0.55)
        } else {
            LINE
        };
        button::Style {
            background: Some(Background::Color(fill)),
            text_color: TEXT,
            border: border(outline, if selected { 1.5 } else { 1.0 }, 12.0),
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
            button::Status::Disabled => color.scale_alpha(0.35),
            button::Status::Active => color,
        };
        button::Style {
            background: Some(Background::Color(fill)),
            text_color: Color::from_rgb(0.03, 0.05, 0.08),
            border: border(Color::TRANSPARENT, 0.0, 8.0),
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
