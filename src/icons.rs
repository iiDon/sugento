//! Small line icons, drawn as SVG and tinted to any colour.

use iced::widget::svg;
use iced::{Color, Element};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Plus,
    Minus,
    Close,
    Send,
    Stop,
    Refresh,
    Settings,
    Branch,
    PullRequest,
    Alert,
    Clock,
    Folder,
    Chat,
    Grid,
    Code,
    Eye,
    User,
    CheckCircle,
    Trash,
    Back,
    Cpu,
    Merge,
    Up,
    Down,
    Open,
    Copy,
    ChevronDown,
    ChevronRight,
    PanelLeft,
    PanelRight,
    Fit,
    Search,
    Map,
    Play,
    /// Lines of a list: the plan page.
    List,
}

macro_rules! icon_svg {
    ($body:literal) => {
        concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">"##,
            $body,
            "</svg>"
        )
    };
}

fn source(icon: Icon) -> &'static str {
    match icon {
        Icon::Plus => icon_svg!(r#"<path d="M12 5v14M5 12h14"/>"#),
        Icon::Up => icon_svg!(r#"<path d="M12 19V5M6 11l6-6 6 6"/>"#),
        Icon::Down => icon_svg!(r#"<path d="M12 5v14M6 13l6 6 6-6"/>"#),
        Icon::Fit => icon_svg!(
            r#"<path d="M4 9V5a1 1 0 0 1 1-1h4M15 4h4a1 1 0 0 1 1 1v4M20 15v4a1 1 0 0 1-1 1h-4M9 20H5a1 1 0 0 1-1-1v-4"/><rect x="8.5" y="8.5" width="7" height="7" rx="1"/>"#
        ),
        Icon::PanelLeft => {
            icon_svg!(r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16"/>"#)
        }
        Icon::PanelRight => {
            icon_svg!(r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M15 4v16"/>"#)
        }
        Icon::ChevronDown => icon_svg!(r#"<path d="m6 9 6 6 6-6"/>"#),
        Icon::ChevronRight => icon_svg!(r#"<path d="m9 6 6 6-6 6"/>"#),
        Icon::Open => icon_svg!(r#"<path d="M7 17 17 7M9 7h8v8"/>"#),
        Icon::Copy => icon_svg!(
            r#"<rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V6a1 1 0 0 1 1-1h9"/>"#
        ),
        Icon::Minus => icon_svg!(r#"<path d="M5 12h14"/>"#),
        Icon::Close => icon_svg!(r#"<path d="M6 6l12 12M18 6L6 18"/>"#),
        Icon::Send => icon_svg!(r#"<path d="M12 19V5M6 11l6-6 6 6"/>"#),
        Icon::Stop => icon_svg!(r#"<rect x="7" y="7" width="10" height="10" rx="2"/>"#),
        Icon::Refresh => icon_svg!(
            r#"<path d="M20 11a8 8 0 0 0-14.9-3M4 5v3.5h3.5M4 13a8 8 0 0 0 14.9 3M20 19v-3.5h-3.5"/>"#
        ),
        Icon::Settings => icon_svg!(
            r#"<path d="M4 7h8M16 7h4M4 17h4M12 17h8"/><circle cx="14" cy="7" r="2"/><circle cx="10" cy="17" r="2"/>"#
        ),
        Icon::Branch => icon_svg!(
            r#"<circle cx="6" cy="6" r="2.2"/><circle cx="6" cy="18" r="2.2"/><circle cx="18" cy="8" r="2.2"/><path d="M6 8.2v7.6M18 10.2C18 14 8 12 6 15.8"/>"#
        ),
        Icon::PullRequest => icon_svg!(
            r#"<circle cx="6" cy="6" r="2.2"/><circle cx="6" cy="18" r="2.2"/><circle cx="18" cy="18" r="2.2"/><path d="M6 8.2v7.6M18 15.8V10a3 3 0 0 0-3-3h-3M13.5 4.5 11 7l2.5 2.5"/>"#
        ),
        Icon::Alert => {
            icon_svg!(r#"<circle cx="12" cy="12" r="9"/><path d="M12 7.5v5.5M12 16.4v.2"/>"#)
        }
        Icon::Clock => icon_svg!(r#"<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>"#),
        Icon::Folder => icon_svg!(
            r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>"#
        ),
        Icon::Chat => icon_svg!(
            r#"<path d="M4 6a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-7l-4.5 3.5V17H6a2 2 0 0 1-2-2z"/>"#
        ),
        Icon::Grid => icon_svg!(
            r#"<rect x="4" y="4" width="7" height="7" rx="1.5"/><rect x="13" y="4" width="7" height="7" rx="1.5"/><rect x="4" y="13" width="7" height="7" rx="1.5"/><rect x="13" y="13" width="7" height="7" rx="1.5"/>"#
        ),
        Icon::Code => icon_svg!(r#"<path d="M8 7l-5 5 5 5M16 7l5 5-5 5"/>"#),
        Icon::Search => icon_svg!(r#"<circle cx="11" cy="11" r="6.5"/><path d="m16 16 4.5 4.5"/>"#),
        Icon::Map => {
            icon_svg!(r#"<path d="M9 5 3.5 7v12L9 17l6 2 5.5-2V5L15 7zM9 5v12M15 7v12"/>"#)
        }
        Icon::Play => icon_svg!(r#"<path d="M7 5v14l12-7z"/>"#),
        Icon::List => icon_svg!(
            r#"<path d="M9 6h11M9 12h11M9 18h11"/><circle cx="4.5" cy="6" r="1"/><circle cx="4.5" cy="12" r="1"/><circle cx="4.5" cy="18" r="1"/>"#
        ),
        Icon::Eye => icon_svg!(
            r#"<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="3"/>"#
        ),
        Icon::User => {
            icon_svg!(
                r#"<circle cx="12" cy="8" r="3.5"/><path d="M5 20c0-3.5 3-6 7-6s7 2.5 7 6"/>"#
            )
        }
        Icon::CheckCircle => {
            icon_svg!(r#"<circle cx="12" cy="12" r="9"/><path d="M8 12.5l3 3 5-6"/>"#)
        }
        Icon::Trash => {
            icon_svg!(r#"<path d="M4 7h16M9 7V4.5h6V7M6.5 7l1 12.5h9l1-12.5"/>"#)
        }
        Icon::Back => icon_svg!(r#"<path d="M19 12H5M11 6l-6 6 6 6"/>"#),
        Icon::Cpu => icon_svg!(
            r#"<rect x="6" y="6" width="12" height="12" rx="2"/><path d="M10 10h4v4h-4zM9 3v3M15 3v3M9 18v3M15 18v3M3 9h3M3 15h3M18 9h3M18 15h3"/>"#
        ),
        Icon::Merge => icon_svg!(
            r#"<circle cx="6" cy="6" r="2.2"/><circle cx="6" cy="18" r="2.2"/><circle cx="18" cy="13" r="2.2"/><path d="M6 8.2v7.6M6 8.2c0 4 4 4.8 9.8 4.8"/>"#
        ),
    }
}

/// An icon of the given size, drawn in one colour.
pub fn icon<'a, Message: 'a>(which: Icon, size: f32, color: Color) -> Element<'a, Message> {
    svg(svg::Handle::from_memory(source(which).as_bytes()))
        .width(size)
        .height(size)
        .style(move |_, _| svg::Style { color: Some(color) })
        .into()
}

/// The Sugento symbol.
pub fn logo<'a, Message: 'a>(size: f32) -> Element<'a, Message> {
    const SYMBOL: &[u8] = include_bytes!("../assets/logo/sugento-symbol-color.svg");
    svg(svg::Handle::from_memory(SYMBOL))
        .width(size)
        .height(size)
        .into()
}
