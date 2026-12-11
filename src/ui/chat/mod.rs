//! The chat as rows (issue #132), behind the `SUGENTO_CHAT_ROWS` switch until
//! it replaces the old view.
//!
//! `row` says what the rows are, `window` which of them to build, and `view`
//! draws them with the widgets of the old chat. This is a child of `ui`, so it
//! can use those widgets without making them public.

mod row;
mod view;
mod window;

pub use row::live_text;
pub use view::{extras, log};
pub use window::{Key, View};
