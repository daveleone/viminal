//! Headless terminal backend for Viminal:
//! - `alacritty_terminal` state + cross-platform PTY session with inline OSC 133/7/7777 extraction
//! - Embedded shell integration hooks (PowerShell PSReadLine Vi + OSC 133)
//! - Reusable zero-alloc `RenderSnapshot` & `vim::TextSource` adapter
//! - Legacy xterm, Kitty keyboard protocol, Windows `win32-input-mode`, SGR mouse & paste encoders

pub mod color;
pub mod config;
pub mod conpty;
pub use conpty::{ConPtyBackendInfo, ConPtySource, detect_conpty_backend};
pub mod pane_tree;
pub use config::{
    Config, FontConfig, HintRuleConfig, HintsConfig, KeysConfig, ScrollbackConfig, ShellConfig,
    TabLayout, UiConfig, VimConfig,
};
pub use pane_tree::{FocusDir, LayoutNode, PaneId, PaneRect, PaneTree, SplitAxis};
pub mod input;
pub mod osc;
pub mod prompt_bridge;
pub mod session;
pub mod shell;
pub mod snapshot;
pub mod tabs;
pub mod workspace_state;
pub use prompt_bridge::{PromptBridge, PromptEditRequest, PromptEditResponse};
pub use tabs::{Tab, TabId, TabManager};
pub use workspace_state::{SavedLayoutNode, SavedSplitAxis, SavedTab, WorkspaceSnapshot};

pub use alacritty_terminal::term::TermMode;
pub use color::{Palette, RgbColor};
pub use input::{
    InputKey, KeyEventKind, KeyModifiers, LogicalKey, encode_key, encode_paste, encode_sgr_mouse,
};
pub use osc::{OscEvent, OscScanner, ShellViMode, ZoneTracker, parse_osc7_cwd};
pub use session::{SessionConfig, TermError, TermEvent, TerminalSession};
pub use snapshot::{
    CellFlags, CursorShapeKind, CursorSnapshot, RenderSnapshot, SnapshotCell, TermTextSource,
    populate_snapshot, populate_snapshot_with_contrast,
};
