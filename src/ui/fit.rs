//! Words that fit their place: one line that ends in "…", or a few lines
//! that stop after a whole line with "…". Both are measured with the font
//! they are drawn in, so a word is never cut without the "…". The full text
//! shows on hover.

use std::cell::RefCell;
use std::num::NonZeroUsize;

use iced::advanced::text::{Paragraph, Renderer};
use iced::widget::{container, responsive, text};
use iced::{Color, Fill, Font, Length};
use lru::LruCache;
use unicode_segmentation::UnicodeSegmentation;

use super::{El, tooltip};

const MORE: char = '\u{2026}';

// Responsive rebuilds its child on every layout. Keep the result across
// layouts, including the binary search, without retaining old boards forever.
#[derive(Hash, PartialEq, Eq)]
struct Fit {
    words: String,
    font: Font,
    size: u32,
    width: u32,
    rows: Option<usize>,
}

thread_local! {
    static FITS: RefCell<LruCache<Fit, String>> =
        RefCell::new(LruCache::new(NonZeroUsize::new(4096).unwrap()));
}

fn cached(
    words: &str,
    size: f32,
    font: Font,
    width: f32,
    rows: Option<usize>,
    fits: impl Fn(&str) -> bool,
) -> String {
    if words.is_empty() {
        return String::new();
    }
    let key = Fit {
        words: words.to_owned(),
        font,
        size: size.to_bits(),
        width: width.to_bits(),
        rows,
    };
    FITS.with_borrow_mut(|cache| cache.get_or_insert(key, || ellipsize(words, fits)).clone())
}

/// `words` as they are when `fits` says so; else the longest start of them
/// that fits with a "…" after it. It is cut between whole letters (a letter
/// keeps its marks, joined emoji stay one), and after a whole word when one
/// ends near the cut. `fits` must say yes for every shorter start once it
/// says yes for a longer one, as a width or a height does.
pub(crate) fn ellipsize(words: &str, fits: impl Fn(&str) -> bool) -> String {
    if words.is_empty() || fits(words) {
        return words.to_owned();
    }
    if !fits("…") {
        return String::new();
    }
    // Every possible cut, including the empty prefix, is a grapheme boundary.
    let ends: Vec<_> = words.grapheme_indices(true).map(|(at, _)| at).collect();
    let with_more = |end: usize| {
        let kept = trim(&words[..end]);
        format!("{kept}{MORE}")
    };
    // Keep `low` letters: the most that fit with the "…".
    let (mut low, mut high) = (0, ends.len());
    while low + 1 < high {
        let mid = (low + high) / 2;
        if fits(&with_more(ends[mid])) {
            low = mid;
        } else {
            high = mid;
        }
    }
    with_more(word_end(words, ends[low]))
}

/// Words, and the parts of a branch name, end at these.
fn gap(c: char) -> bool {
    c.is_whitespace() || matches!(c, '-' | '/' | '_')
}

/// `end`, moved back to the end of the last whole word when the cut is in
/// the middle of one and that keeps most of the line.
fn word_end(words: &str, end: usize) -> usize {
    let kept = &words[..end];
    let mid_word = !kept.ends_with(gap) && words[end..].chars().next().is_some_and(|c| !gap(c));
    if !mid_word {
        return end;
    }
    match kept.rfind(gap) {
        // Less than three fifths kept would waste the room: cut the word.
        Some(at) if at > 0 && kept[..at].chars().count() * 5 >= kept.chars().count() * 3 => at,
        _ => end,
    }
}

/// No space or separator just before the "…".
fn trim(kept: &str) -> &str {
    kept.trim_end_matches(|c: char| gap(c) || matches!(c, ',' | ';' | ':' | '·' | '.'))
}

/// Measure with the same wrapping as the label. Even one line can be too
/// wide when there is less room than a single glyph.
fn measured(words: &str, size: f32, font: Font, width: f32, wrap: text::Wrapping) -> iced::Size {
    use iced::advanced::text::Text;
    let paragraph = <iced::Renderer as Renderer>::Paragraph::with_text(Text {
        content: words,
        bounds: iced::Size::new(width, f32::INFINITY),
        size: size.into(),
        line_height: text::LineHeight::default(),
        font,
        align_x: text::Alignment::Default,
        align_y: iced::alignment::Vertical::Top,
        shaping: text::Shaping::Advanced,
        wrapping: wrap,
    });
    paragraph.min_bounds()
}

/// The height of one line of text in `size`.
fn line_height(size: f32) -> f32 {
    text::LineHeight::default().to_absolute(size.into()).0
}

/// Shown words, with the whole text on hover when they were cut.
fn hover<'a>(shown: String, words: &str, label: impl Into<El<'a>>) -> El<'a> {
    if shown == words {
        label.into()
    } else {
        tooltip(label, words.to_owned())
            .delay(std::time::Duration::from_millis(400))
            .into()
    }
}

/// One line of `words` in the room it gets, ending in "…" when they do not
/// fit. A line break in them becomes a space.
pub(super) fn line<'a>(words: String, size: f32, font: Font, color: Color) -> El<'a> {
    let words = words.replace(['\r', '\n'], " ");
    responsive(move |space| {
        let shown = cached(&words, size, font, space.width, None, |s| {
            measured(s, size, font, space.width, text::Wrapping::None).width <= space.width
        });
        let label = text(shown.clone())
            .width(if shown.is_empty() {
                Fill
            } else {
                Length::Shrink
            })
            .size(size)
            .font(font)
            .color(color)
            .shaping(text::Shaping::Advanced)
            .wrapping(text::Wrapping::None);
        container(hover(shown, &words, label))
            .width(Fill)
            .clip(true)
            .into()
    })
    .width(Fill)
    .height(line_height(size).ceil())
    .into()
}

/// `words` wrapped in the room they get, at most `most` lines and only as
/// many whole lines as the height holds; the last one ends in "…" when they
/// go on. `height` is the room's: `Fill` takes what is left in a column.
pub(super) fn lines<'a>(
    words: String,
    size: f32,
    font: Font,
    color: Color,
    most: usize,
    height: Length,
) -> El<'a> {
    responsive(move |space| {
        let line = line_height(size);
        // A pixel to spare, so a room made for two lines holds two.
        let room = ((space.height + 1.0) / line).floor() as usize;
        let rows = room.min(most);
        let shown = cached(&words, size, font, space.width, Some(rows), |s| {
            let bounds = measured(s, size, font, space.width, text::Wrapping::WordOrGlyph);
            bounds.width <= space.width && bounds.height <= rows as f32 * line + 0.5
        });
        let label = text(shown.clone())
            .size(size)
            .font(font)
            .color(color)
            .shaping(text::Shaping::Advanced)
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Fill);
        container(hover(shown, &words, label))
            .width(Fill)
            .max_height(rows as f32 * line + 1.0)
            .clip(true)
            .into()
    })
    .width(Fill)
    .height(height)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::cells;

    /// A stand-in for the font: every letter is one wide.
    fn at_most(room: usize) -> impl Fn(&str) -> bool {
        move |s: &str| s.chars().count() <= room
    }

    #[test]
    fn words_that_fit_stay_whole() {
        assert_eq!(
            ellipsize("Login page shipped", at_most(30)),
            "Login page shipped"
        );
        assert_eq!(ellipsize("", at_most(0)), "");
    }

    #[test]
    fn a_long_line_ends_after_a_whole_word_with_an_ellipsis() {
        let cut = ellipsize("Login page shipped and checked", at_most(14));
        assert_eq!(cut, "Login page\u{2026}");
        let cut = ellipsize("Problem: Could not reach the model", at_most(31));
        assert_eq!(cut, "Problem: Could not reach the\u{2026}");
        // No ":" or space is left before the "…".
        let cut = ellipsize("Checks running: 17 of 20 passed", at_most(17));
        assert_eq!(cut, "Checks running\u{2026}");
    }

    #[test]
    fn a_word_too_long_for_the_line_is_cut_with_an_ellipsis() {
        let cut = ellipsize("Internationalisation", at_most(8));
        assert_eq!(cut, "Interna\u{2026}");
        // A short first word would waste the line: the long one is cut.
        let cut = ellipsize("A supercalifragilistic word", at_most(12));
        assert_eq!(cut, "A supercali\u{2026}");
    }

    #[test]
    fn a_long_branch_name_is_cut_after_a_part() {
        let cut = ellipsize("send-the-gift-card-by-email", at_most(20));
        assert_eq!(cut, "send-the-gift-card\u{2026}");
        let cut = ellipsize("feature/checkout_totals_rounding", at_most(24));
        assert_eq!(cut, "feature/checkout_totals\u{2026}");
    }

    #[test]
    fn right_to_left_words_are_cut_at_a_word_with_their_marks() {
        // "Problem: could not reach the model" in Arabic, with marks.
        let words = "مُشكِلة: تعذَّر الوصول إلى النموذج";
        let cut = ellipsize(words, at_most(23));
        assert!(cut.ends_with(MORE), "{cut}");
        assert!(cut.chars().count() <= 23, "{cut}");
        let kept = cut.trim_end_matches(MORE);
        assert!(words.starts_with(kept), "{cut}");
        // It stops after a whole word.
        assert_eq!(kept, "مُشكِلة: تعذَّر الوصول");
        // A mark is never cut from its letter: "ذَّ" stays whole.
        let one_word = "تعذَّر";
        for room in 1..one_word.chars().count() {
            let cut = ellipsize(one_word, at_most(room));
            let kept = cut.trim_end_matches(MORE);
            let last = kept.chars().last();
            let next = one_word[kept.len()..].chars().next();
            assert!(
                next.is_none_or(|c| cells(c) != 0),
                "a mark left behind at {room}: {cut} (after {last:?})"
            );
        }
    }

    #[test]
    fn joined_emoji_stay_whole() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        let words = format!("ab{family}cd");
        let cut = ellipsize(&words, at_most(6));
        assert_eq!(cut, "ab\u{2026}");
    }

    #[test]
    fn nothing_fits_but_the_ellipsis() {
        assert_eq!(ellipsize("Waiting", at_most(1)), "\u{2026}");
        assert_eq!(ellipsize("Waiting", at_most(0)), "");
        assert_eq!(ellipsize("", |_| false), "");
    }

    #[test]
    fn mixed_directions_and_cjk_keep_the_logical_prefix() {
        assert_eq!(ellipsize("تحديث API الآن", at_most(11)), "تحديث API…");
        assert_eq!(ellipsize("Fix عطل today", at_most(9)), "Fix عطل…");
        assert_eq!(ellipsize("修复登录页面", at_most(4)), "修复登…");
    }

    #[test]
    fn a_cut_keeps_flags_and_combining_marks_together() {
        for letter in ["🇸🇦", "か\u{3099}", "कि", "e\u{301}"] {
            let words = format!("a{letter}bc");
            assert_eq!(ellipsize(&words, at_most(3)), "a…");
            assert_eq!(ellipsize(&words, at_most(4)), format!("a{letter}…"));
        }
    }

    #[test]
    fn identical_layouts_do_not_measure_again() {
        let calls = std::cell::Cell::new(0);
        let fit = |words, width, rows| {
            cached(words, 14.0, Font::DEFAULT, width, rows, |s| {
                calls.set(calls.get() + 1);
                s.len() <= 8
            })
        };
        let first = fit("an unchanged card", 120.0, None);
        let count = calls.get();
        assert!(count > 1);
        assert_eq!(fit("an unchanged card", 120.0, None), first);
        assert_eq!(calls.get(), count);
        for (words, width, rows) in [
            ("a new card", 120.0, None),
            ("an unchanged card", 121.0, None),
            ("an unchanged card", 120.0, Some(2)),
        ] {
            let before = calls.get();
            fit(words, width, rows);
            assert!(calls.get() > before);
        }
    }

    #[test]
    fn measured_labels_respect_width_and_whole_lines() {
        let font = Font::DEFAULT;
        let size = 14.0;
        for wrap in [text::Wrapping::None, text::Wrapping::WordOrGlyph] {
            let measure = |s: &str, width| measured(s, size, font, width, wrap);
            let narrow = measure("…", 100.0).width / 2.0;
            let fits = |s: &str, width| {
                let bounds = measure(s, width);
                bounds.width <= width && bounds.height <= 2.0 * line_height(size) + 0.5
            };
            let words = "تحديث API for checkout and testing the new balance on gift cards";
            assert_eq!(ellipsize(words, |s| fits(s, narrow)), "");
            let cut = ellipsize(words, |s| fits(s, 100.0));
            assert!(cut.ends_with(MORE) && fits(&cut, 100.0), "{cut}");
        }
    }
}
