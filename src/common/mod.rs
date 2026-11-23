//! What every part of Corral shares, one file per subject: the palette and styled spans (`style`),
//! string helpers (`text`), the data folder (`paths`), the saved state (`state`), HTTP (`http`),
//! child processes and quit signals (`process`), and the host facts std doesn't expose (`host`).
//! `use crate::common::*` brings them all. No terminal output here: screens live in `tui`.

mod host;
mod http;
mod paths;
mod process;
mod state;
mod style;
mod text;

pub use host::*;
pub use http::*;
pub use paths::*;
pub use process::*;
pub use state::*;
pub use style::*;
pub use text::*;
