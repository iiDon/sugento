# iced RTL caret/selection: upstream report (comment draft)

Status: prepared for #442. **Nothing has been posted upstream.** The owner decides.

## An upstream report already exists

- Open PR **https://github.com/iced-rs/iced/pull/3294** "Fix RTL and mixed BiDi text in text_editor and text_input" (not merged, not a draft, last updated 2026-12-10). It changes `graphics/src/text/editor.rs` and `widget/src/combo_box.rs`. It says it fixes iced issues #1877 (open: "Right-to-left script not showing in `TextInput` widget"), #2102 and #1454.
- Its description is about the same bug: "both hit detection and highlighting is wrong" for RTL in `text_editor`. It switches to cosmic-text's own highlight code, so it needs a newer cosmic-text.
- Latest iced release found: 0.14.0 (still has the bug). No newer release had the fix when this was written.

So: **do not file a new issue.** Post the comment below on PR #3294 (or skip it).

## Comment draft for PR #3294

> Thanks for working on this. I can confirm the bug on iced 0.14.0 / cosmic-text 0.15.0 (Windows, wgpu), and I have a tiny repro that uses only `iced = "0.14"`: three `text_editor`s, set up in code, no input needed.
>
> - Arabic text, caret moved to `DocumentEnd`: the caret is drawn in the middle of the box, far from the text. The logical end of Arabic text is its visual left end.
> - Arabic + English (`مرحبا Rust 123 بالعالم`), `SelectAll`: the highlight is a block at the left edge of the box. The text is drawn on the right.
>
> Cause (as far as I can tell): `text_editor`'s cursor/selection code in `iced_graphics` adds up glyph widths (`glyph.w`) from the left edge in logical order, but cosmic-text lays RTL runs out in reverse (visual order, per-glyph `x`, bidi `level`). Hit testing uses the shaped layout, so clicks and drawing disagree.
>
> A few cases that a fix should cover, which we hit in practice:
> - caret at a bidi boundary needs the cursor affinity (before/after) to pick the side;
> - in a mixed line, a logical range can be several separate visual rectangles;
> - Left/Right should move to the visual neighbour; Home/End to the visual edges;
> - a selected line break has no glyph and still needs a mark on the last wrapped row.
>
> Repro and screenshots: <attach `docs/upstream/iced-rtl-repro` and the two PNGs from `docs/upstream/img/`>. Happy to test the PR against our app (we carry a local patch for this) and report back.

## Environment

| | |
|---|---|
| iced | 0.14.0 (`iced_widget` 0.14.2, `iced_graphics` 0.14.0) |
| cosmic-text | 0.15.0 |
| OS / renderer | Windows 11, default (wgpu) renderer |

## Reproduction

Standalone project: [`iced-rtl-repro/`](iced-rtl-repro/) (own `[workspace]`, not part of Sugento's workspace, so CI does not build it).

```text
cd docs/upstream/iced-rtl-repro
cargo run --release -- arabic   # focus editor 1: caret at the end of Arabic text
cargo run --release -- select   # focus editor 2: select-all on Arabic + English
cargo run --release -- mixed    # focus editor 3: caret at the end of Arabic + English
```

Only the focused editor draws its caret and selection, hence the argument. The content is set with `Content::perform(Action::Move(Motion::DocumentEnd))` and `Action::SelectAll`; no mouse or keyboard is used. The caret blinks, so a screenshot may catch it in the "off" phase.

## Expected vs actual

| Case | Expected | Actual (iced 0.14.0) |
|---|---|---|
| Arabic, caret at logical end | Caret at the left end of the text (the visual end of an RTL line) | Caret in the middle of the box, about as far from the left edge as the summed glyph widths (see screenshot 1) |
| Arabic + English, select all | Highlight covers the whole text, on the right where it is drawn | Highlight is a block at the left edge of the box, away from the text (screenshot 2) |
| Mixed line, partial selection | One rectangle per visual run, over the selected glyphs | Not captured by the repro. Sugento's #440 tests show the stock code uses summed widths here too |
| Left/Right/Home/End | Move by visual position | Not captured by the repro (needs key input). Reported from Sugento's use of the stock editor |

![caret](img/stock-arabic.png)

Screenshot 1: editor 1 focused. The caret sits well left of the text.

![selection](img/stock-select.png)

Screenshot 2: editor 2 focused. The blue block is the selection of the whole line, drawn at the left edge.

Screenshots were taken from the repro's own window only, by its process id (`PrintWindow`), with no input simulated.

## Where the bug likely lives

- `iced_graphics` 0.14.0, `src/text/editor.rs`:
  - The free function `highlight_line` (selection rectangles, around line 781) sums `glyph.w` of the glyphs before/after the selection from the left edge, in logical order.
  - `Editor::cursor` (around lines 225-255, the caret position) does the same: `take_while(|glyph| cursor.index > glyph.start).map(|glyph| glyph.w).sum()`.
  - Both ignore `LayoutGlyph::x` and `LayoutGlyph::level`, which cosmic-text already computes during shaping. Using them (or cosmic-text's own `Editor::selection_bounds`/highlight helpers, as PR #3294 does) gives the right places.
- cosmic-text 0.15: shaping and bidi are fine (the text itself is drawn correctly). PR #3294 notes it needs a cosmic-text change (pop-os/cosmic-text#491), so part of the fix may be there.
- Same family: `text_input` (iced issue #1877).

## Sugento's workaround (PR #440)

Sugento carries a patched copy of `iced_graphics` 0.14.0 in `vendor/iced_graphics`, wired in with `[patch.crates-io]`. Only `src/text/editor.rs` differs; see `vendor/iced_graphics/PATCH.md`. The patch:

- reads the cached shaped glyph positions, bidi levels and cursor affinity for the caret and the selection;
- draws one rectangle per visible run, so mixed lines highlight the right words;
- moves Left/Right to the visual neighbour in mixed rows, Home/End to the visual edges (Shift+Home/End select to the logical bounds);
- keeps cosmic-text's grapheme stepping, hit testing and wrapping;
- marks a selected line break on the last wrapped row.

When iced ships a fix, delete the vendor copy and the patch entry (see #442).
