//! Pure-Rust native Vim engine for Viminal (zero GPUI/PTY dependencies).
//!
//! The engine is a deterministic state machine: the host feeds [`VimKey`]s
//! together with a read-only [`TextSource`] view of the terminal grid and
//! scrollback, and applies the returned [`Effect`]s (move cursor, yank to a
//! register/clipboard, scroll, pass keys through to the PTY, ...).

mod buffer;
pub use buffer::{BufferAction, RopeBuffer};
mod effect;
mod engine;
mod extract;
mod hints;
pub use hints::{HintKind, HintMatch, HintOptions, HintRule, find_hints, find_hints_with_options};
mod keymap;
mod keys;
pub use keymap::{KeymapMatch, KeymapTrie};
mod marks;
mod motion;
mod registers;
mod search;
mod text;
mod textobj;
mod types;
mod zones;

pub mod test_support;

pub use effect::{Effect, ExCmd, Mode, PaneCmd, Selection, SelectionKind};
pub use engine::{EngineOptions, MAX_COUNT, VimEngine};
pub use keys::{KeyCode, KeyMod, KeyParseError, VimKey};
pub use marks::{JumpList, Marks};
pub use registers::{RegisterContent, Registers};
pub use search::find_matches;
pub use text::{LogicalLine, clamp_and_normalize, row_content_len};
pub use types::{
    CellView, CellWidth, EditableTextSource, GridPos, LineId, SemanticZone, TextRange, TextSource,
};
