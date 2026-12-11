//! Pasting an image into the chat box: read it from the clipboard, keep it
//! until the message is sent, then save it as a PNG file for the agent.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use iced::widget::image::Handle;

/// The most images one message can carry.
pub const MAX_IMAGES: usize = 10;

/// An image that waits in the message box.
#[derive(Debug, Clone)]
pub struct PastedImage {
    pub width: u32,
    pub height: u32,
    /// Four bytes per pixel: red, green, blue, alpha.
    pub rgba: Vec<u8>,
    /// A small copy for the message box, made once.
    pub thumb: Handle,
    /// The file it was saved to, when it came back from a held message.
    /// Such an image is sent from that file, not saved again.
    pub saved: Option<PathBuf>,
}

/// The longest side of the small copy: twice what is shown, for sharp screens.
const THUMB: u32 = 72;

impl PastedImage {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        let step = width.max(height).div_ceil(THUMB).max(1);
        let (small_width, small_height) = ((width / step).max(1), (height / step).max(1));
        let mut small = Vec::with_capacity((small_width * small_height * 4) as usize);
        // Every `step`th pixel is enough for a picture this small.
        for y in 0..small_height {
            for x in 0..small_width {
                let at = ((y * step * width + x * step) * 4) as usize;
                small.extend_from_slice(rgba.get(at..at + 4).unwrap_or(&[0; 4]));
            }
        }
        Self {
            width,
            height,
            rgba,
            thumb: Handle::from_rgba(small_width, small_height, small),
            saved: None,
        }
    }
}

/// The image on the clipboard, if a paste should attach one. Text wins:
/// some programs (spreadsheets, word processors) also put a picture of the
/// copied text on the clipboard, and that must still paste as text.
pub fn clipboard_image() -> Option<PastedImage> {
    let mut clipboard = arboard::Clipboard::new().ok()?;
    if clipboard.get_text().is_ok_and(|text| !text.is_empty()) {
        return None;
    }
    let image = clipboard.get_image().ok()?;
    Some(PastedImage::new(
        u32::try_from(image.width).ok()?,
        u32::try_from(image.height).ok()?,
        image.bytes.into_owned(),
    ))
}

/// A small made-up image, for demo screenshots.
pub fn sample() -> PastedImage {
    PastedImage::new(640, 480, vec![128; 640 * 480 * 4])
}

/// The short label of the chip, such as `Image 1 · 640×480`.
pub fn label(number: usize, image: &PastedImage) -> String {
    format!("Image {number} · {}×{}", image.width, image.height)
}

/// A new name every time: the clock, plus a counter for the same moment.
fn file_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis());
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("image-{millis}-{next}.png")
}

/// Saves the image as a PNG in `folder` and gives back the full path.
pub fn save(folder: &Path, image: &PastedImage) -> Result<PathBuf, String> {
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let path = std::path::absolute(folder.join(file_name())).map_err(|error| error.to_string())?;
    let file = std::fs::File::create(&path).map_err(|error| error.to_string())?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let written = encoder.write_header().and_then(|mut writer| {
        writer.write_image_data(&image.rgba)?;
        writer.finish()
    });
    if let Err(error) = written {
        // Never leave half a picture behind.
        let _ = std::fs::remove_file(&path);
        return Err(error.to_string());
    }
    Ok(path)
}

/// The message the agent gets: the text, then one line per image.
pub fn with_images(text: &str, paths: &[PathBuf]) -> String {
    let lines = paths
        .iter()
        .map(|path| format!("Attached image: {}", path.display()))
        .collect::<Vec<_>>()
        .join("\n");
    match (text.is_empty(), lines.is_empty()) {
        (_, true) => text.to_owned(),
        (true, false) => lines,
        (false, false) => format!("{text}\n\n{lines}"),
    }
}

/// Splits a sent message into its text and the image paths on its last lines.
pub fn split_attached(words: &str) -> (&str, Vec<&str>) {
    let mut text = words;
    let mut paths = Vec::new();
    while let Some((before, last)) = text.rsplit_once('\n').or(Some(("", text))) {
        let Some(path) = last.strip_prefix("Attached image: ") else {
            break;
        };
        paths.push(path);
        text = before;
        if before.is_empty() {
            break;
        }
    }
    paths.reverse();
    (text.trim_end(), paths)
}

/// Small pictures of sent images by saved path; `None` for a file that could
/// not be read, so it is tried once.
pub type Thumbs = std::cell::RefCell<std::collections::HashMap<String, Option<Handle>>>;

/// An image read back from its saved file. Only the app's own 8-bit RGBA
/// PNGs are read.
pub fn load_saved(path: &Path, folder: &Path) -> Option<PastedImage> {
    if !is_saved_image(path, folder) {
        return None;
    }
    let mut reader = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).ok()?))
        .read_info()
        .ok()?;
    let mut bytes = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut bytes).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    bytes.truncate(info.buffer_size());
    let mut image = PastedImage::new(info.width, info.height, bytes);
    image.saved = Some(path.to_path_buf());
    Some(image)
}

/// Deletes a saved image file. Only the app's own images in `folder` are
/// touched; anything else is left alone.
pub fn discard(path: &Path, folder: &Path) {
    if is_saved_image(path, folder) {
        let _ = std::fs::remove_file(path);
    }
}

/// The small picture of a saved image, read back from its file (for images
/// sent before a restart).
pub fn thumb_from_file(path: &Path, folder: &Path) -> Option<Handle> {
    load_saved(path, folder).map(|image| image.thumb)
}

/// Whether `path` is one of the app's own saved images, so a click may open it.
pub fn is_saved_image(path: &Path, folder: &Path) -> bool {
    path.parent() == Some(folder)
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("image-") && name.ends_with(".png"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_unique_safe_png_names() {
        let (first, second) = (file_name(), file_name());
        assert_ne!(first, second);
        for name in [first, second] {
            assert!(name.ends_with(".png"), "{name}");
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.'),
                "{name}"
            );
        }
    }

    #[test]
    fn image_paths_are_added_to_the_message() {
        let one = [PathBuf::from("a.png")];
        let two = [PathBuf::from("a.png"), PathBuf::from("b.png")];
        assert_eq!(with_images("Hello", &[]), "Hello");
        assert_eq!(with_images("Hello", &one), "Hello\n\nAttached image: a.png");
        assert_eq!(with_images("", &one), "Attached image: a.png");
        assert_eq!(
            with_images("Hello", &two),
            "Hello\n\nAttached image: a.png\nAttached image: b.png"
        );
    }

    #[test]
    fn sent_text_is_split_from_its_image_lines() {
        let (text, paths) = split_attached("Hello\n\nAttached image: a.png\nAttached image: b.png");
        assert_eq!((text, paths), ("Hello", vec!["a.png", "b.png"]));
        let (text, paths) = split_attached("Attached image: a.png");
        assert_eq!((text, paths), ("", vec!["a.png"]));
        let (text, paths) = split_attached("Just words\nAttached image: in the middle\nmore");
        assert_eq!(
            (text, paths.len()),
            ("Just words\nAttached image: in the middle\nmore", 0)
        );
    }

    #[test]
    fn only_saved_images_in_the_folder_may_open() {
        let folder = Path::new("data/images");
        assert!(is_saved_image(&folder.join("image-1-0.png"), folder));
        assert!(!is_saved_image(Path::new("data/secret.exe"), folder));
        assert!(!is_saved_image(
            &folder.join("..").join("image-1.png"),
            folder
        ));
    }

    #[test]
    fn a_saved_image_gives_its_small_picture_back() {
        let folder = std::env::temp_dir().join(format!("sugento-thumb-{}", std::process::id()));
        let path = save(&folder, &sample()).expect("saved");
        let folder = std::path::absolute(&folder).unwrap();
        assert!(thumb_from_file(&path, &folder).is_some());
        assert!(thumb_from_file(&path, Path::new("elsewhere")).is_none());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
