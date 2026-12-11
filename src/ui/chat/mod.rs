//! The chat as rows (issue #132), behind the `SUGENTO_CHAT_ROWS` switch until
//! it replaces the old view.
//!
//! `row` says what the rows are, `window` which of them to build, and `view`
//! lists them. `message` draws one message, with `text` for its words as
//! `markdown` reads them. This is a child of `ui`, so it can use the widgets of
//! the old chat without making them public.

mod markdown;
mod message;
mod row;
mod text;
mod view;
mod window;

pub use row::live_text;
pub use view::{Event, extras, follow, log, sync, update};
pub use window::{Key, View};
