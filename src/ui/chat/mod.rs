//! The chat as rows (issue #132).
//!
//! `row` says what the rows are, `window` which of them to build (and whose
//! words to make: only those near the screen get editors), and `view`
//! lists them. `message` draws one message, with `text` for its words as
//! `markdown` reads them and `code` for the colours of its code, `tools` the
//! steps and folded turns, `diff` the files a worker's turn changed, `hover` its action bar, and `composer` the box the
//! user writes in. `filter` picks one conversation, and `search` finds words
//! in it (Ctrl+F). This is a child of `ui`, so it can use its widgets without
//! making them public.

mod code;
mod composer;
mod diff;
mod filter;
mod hover;
mod markdown;
mod message;
mod row;
mod search;
mod text;
mod tools;
mod view;
mod window;

pub use code::warm;
#[cfg(test)]
pub use composer::suggestion_for;
pub use composer::{recall, view as composer};
pub use diff::Open as OpenDiff;
pub use filter::Filter;
pub use row::live_text;
pub use search::{Find, keys as search_keys};
pub use view::{Event, extras, follow, hold, keep, log, replies, sync, update};
pub use window::{Key, View};
