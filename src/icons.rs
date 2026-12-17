//! Small line icons, drawn as SVG and tinted to any colour, and the marks of
//! the tools the agents run on.

use std::sync::LazyLock;

use iced::advanced::svg::Svg;
use iced::widget::canvas::{Frame, Path};
use iced::widget::{canvas, container, svg, text};
use iced::{Color, Element, Point, Rectangle, Renderer, Size, Theme, Vector, mouse};

use crate::map::{MIN_SCALE, MIN_TEXT};
use crate::model::Provider;
use crate::style::{BG, BLUE, CLAUDE, INK, TEXT, bold, mark, panel};
use crate::words;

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
    /// A plain check mark: a filter chip that is on.
    Check,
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
        Icon::Check => icon_svg!(r#"<path d="M5 12.5l4.5 4.5L19 7.5"/>"#),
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

/// How a tool is shown next to its name, its models and its agents.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Brand {
    /// OpenAI's own Blossom, the official white file for dark backgrounds,
    /// placed whole with its built-in clear space (see assets/brands).
    OpenAi,
    /// A coloured initial. Anthropic and Google allow their logos only with
    /// approval first, so Claude and Gemini keep this (see assets/brands).
    Initial(&'static str, Color),
}

/// The mark of a tool. Every badge in the app comes from here.
pub fn brand(provider: Provider) -> Brand {
    match provider {
        Provider::Codex => Brand::OpenAi,
        Provider::Claude | Provider::Gemini => {
            Brand::Initial(words::initial(provider), provider_color(provider))
        }
    }
}

/// The colour that stands for a tool: its badge, and the tint of its chips.
pub fn provider_color(provider: Provider) -> Color {
    match provider {
        Provider::Claude => CLAUDE,
        Provider::Codex => TEXT,
        Provider::Gemini => BLUE,
    }
}

/// The official OpenAI Blossom, read once and kept for every frame.
fn openai_blossom() -> &'static svg::Handle {
    static HANDLE: LazyLock<svg::Handle> = LazyLock::new(|| {
        svg::Handle::from_memory(&include_bytes!("../assets/brands/openai-blossom-white.svg")[..])
    });
    &HANDLE
}

/// How much of the Blossom file's width the Blossom itself takes: the rest is
/// the clear space OpenAI builds into the file, which must stay.
pub const BLOSSOM_SHARE: f32 = 0.487;
/// The whole Blossom file is drawn this much bigger than the badge box, so the
/// Blossom looks as big as the other badges. Only its empty clear space
/// reaches past the box, never into the text next to it.
const BLOSSOM_FILE: f32 = 1.7;

/// A tool's mark in a square of `size`, for chips, headers and lists.
pub fn provider_mark<'a, Message: 'a>(provider: Provider, size: f32) -> Element<'a, Message> {
    match brand(provider) {
        Brand::OpenAi => canvas(Blossom).width(size).height(size).into(),
        Brand::Initial(initial, tint) => {
            container(text(initial).size(size * mark::INK).font(bold()).color(INK))
                .center_x(size)
                .center_y(size)
                .style(panel(tint, tint, size * mark::CORNER))
                .into()
        }
    }
}

/// A tool's mark as a round badge drawn on a canvas, centred on `at`, about
/// `size` in radius: the corner badge of a map circle. `fade` dims it.
pub fn draw_provider_mark(frame: &mut Frame, provider: Provider, at: Point, size: f32, fade: f32) {
    match brand(provider) {
        Brand::OpenAi => {
            // Back the full square, including its transparent corners. Move
            // outward so the backing clears the node's central initial.
            let file = size * 1.5 / BLOSSOM_SHARE;
            let offset = file / 2.0 - size * 0.8;
            let bounds = Rectangle::new(at - Vector::new(offset, offset), Size::new(file, file));
            frame.fill_rectangle(bounds.position(), bounds.size(), BG);
            frame.draw_svg(bounds, Svg::new(openai_blossom().clone()).opacity(fade));
        }
        Brand::Initial(initial, tint) => {
            frame.fill(&Path::circle(at, size + 1.5), BG.scale_alpha(fade));
            frame.fill(&Path::circle(at, size), tint.scale_alpha(fade));
            frame.fill_text(canvas::Text {
                content: initial.to_owned(),
                position: at,
                color: INK.scale_alpha(fade),
                size: (size * 1.15).max(MIN_TEXT / MIN_SCALE).into(),
                font: bold(),
                align_x: iced::alignment::Horizontal::Center.into(),
                align_y: iced::alignment::Vertical::Center,
                ..canvas::Text::default()
            });
        }
    }
}

/// Draws the whole Blossom file centred on its box and bigger than it: the
/// box keeps rows the same height, the file keeps its clear space.
struct Blossom;

impl<Message> canvas::Program<Message> for Blossom {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let file = bounds.width.min(bounds.height) * BLOSSOM_FILE;
        let center = Point::new(bounds.width / 2.0, bounds.height / 2.0);
        frame.draw_svg(
            Rectangle::new(
                center - Vector::new(file, file) / 2.0,
                Size::new(file, file),
            ),
            Svg::new(openai_blossom().clone()),
        );
        vec![frame.into_geometry()]
    }
}

/// The Sugento symbol.
pub fn logo<'a, Message: 'a>(size: f32) -> Element<'a, Message> {
    const SYMBOL: &[u8] = include_bytes!("../assets/logo/sugento-symbol-color.svg");
    svg(svg::Handle::from_memory(SYMBOL))
        .width(size)
        .height(size)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_tool_maps_to_its_mark() {
        assert_eq!(brand(Provider::Codex), Brand::OpenAi);
        assert_eq!(brand(Provider::Claude), Brand::Initial("C", CLAUDE));
        assert_eq!(brand(Provider::Gemini), Brand::Initial("G", BLUE));
    }

    #[test]
    fn the_openai_file_is_the_published_white_blossom_whole() {
        use sha2::{Digest, Sha256};

        let file = include_bytes!("../assets/brands/openai-blossom-white.svg");
        let hash: String = Sha256::digest(file)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            hash,
            "01d158767c4eec0e47bd617e67759c33da0accd1438be1a8d29dfdb99ce87285"
        );
    }

    #[test]
    fn the_logo_is_read_once_not_every_frame() {
        assert!(std::ptr::eq(openai_blossom(), openai_blossom()));
    }

    /// Every `.rs` file under `src`, with its path.
    fn sources(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let code = std::fs::read_to_string(&path).unwrap();
                out.push((path.display().to_string().replace('\\', "/"), code));
            }
        }
    }

    #[test]
    fn every_badge_site_uses_the_shared_mark() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut all = Vec::new();
        sources(&root, &mut all);
        let file = |name: &str| {
            &all.iter()
                .find(|(path, _)| path.ends_with(&format!("/src/{name}")))
                .unwrap()
                .1
        };
        // Nobody else turns a tool into a badge of their own.
        for (path, code) in &all {
            if path.ends_with("/src/icons.rs") {
                continue;
            }
            assert!(
                !code.contains("words::initial("),
                "{path} draws its own badge"
            );
            assert!(
                !code.contains("fn provider_color("),
                "{path} has its own tool colour"
            );
            assert!(
                !code.contains("fn tool_mark("),
                "{path} has its own tool badge"
            );
        }
        // Model chips (card pill, chat header, team popup, Settings Team
        // page) and the model picker's tool rows.
        let ui = file("ui.rs");
        assert!(ui.contains("row![provider_mark(spec.provider, size * mark::CHIP), name]"));
        assert!(ui.contains("container(model_chip(&agent.spec, z(SMALL)))"));
        assert!(ui.contains("model_chip(&agent.spec, text_size::CAPTION)"));
        assert!(ui.contains("container(model_chip(spec, text_size::LABEL))"));
        assert!(ui.contains("provider_mark(*provider, mark::PICKER)"));
        // The map circles' corner badge.
        assert_eq!(ui.matches("mark: Some(agent.spec.provider)").count(), 2);
        assert!(file("map.rs").contains("crate::icons::draw_provider_mark(frame, provider"));
        // Ctrl+K: an agent's model comes with its mark.
        let palette = file("palette.rs");
        assert!(palette.contains("tool: Some(agent.spec.provider)"));
        assert!(palette.contains("provider_mark(tool, "));
    }
}
