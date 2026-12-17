# Local iced_graphics patch for #435

Source is the crates.io iced_graphics 0.14.0 package (iced-rs/iced
3997291f318a8bc06fa522f5579836fb3feb94df). Only src/text/editor.rs
differs in the library. The MIT license comes from that revision.
The bundled Fira Sans Regular font is licensed under the SIL Open Font
License, version 1.1 or later, as recorded in its font metadata.

The composer uses iced's stock text_editor. Its public API exposes logical
positions but no way to override selection rectangles or the caret.
Use shaped rows for caret placement and visible runs for highlights.
Collapse horizontal selections using the direction of the selected run.
Use visual neighbors for Left and Right in mixed rows. Home and End
follow the visual edges. With Shift they select to the logical bounds
so a reversed run at the edge is included. Keep cosmic-text's
grapheme stepping, shaping, hit testing and wrapping. Mark selected line
breaks on the final wrapped row.

When upgrading iced, remove the Cargo patch and this directory once
cargo test rtl_composer passes against upstream and the mixed-direction
selection renders on the English word. Set SUGENTO_EVIDENCE to an existing
directory to save the headless views.
