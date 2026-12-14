//! Engine modes, selections and the [`Effect`]s emitted to the host.

use crate::keys::VimKey;
use crate::types::{GridPos, LineId};

/// The engine's current input mode.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum Mode {
    /// Keys pass through to the PTY (except the reserved `<C-\>` chords).
    #[default]
    Terminal,
    Normal,
    Visual,
    VisualLine,
    VisualBlock,
    /// Typing a `/` (forward) or `?` (backward) search query.
    Search {
        backward: bool,
    },
    /// Typing a `:` command.
    CommandLine,
    /// Hint labels are displayed (driven by the host).
    Hint,
}

impl Mode {
    /// `true` for `Visual`, `VisualLine` and `VisualBlock`.
    pub const fn is_visual(self) -> bool {
        matches!(self, Mode::Visual | Mode::VisualLine | Mode::VisualBlock)
    }

    /// Short statusline label (`"NORMAL"`, `"V-BLOCK"`, ...).
    pub const fn label(self) -> &'static str {
        match self {
            Mode::Terminal => "TERMINAL",
            Mode::Normal => "NORMAL",
            Mode::Visual => "VISUAL",
            Mode::VisualLine => "V-LINE",
            Mode::VisualBlock => "V-BLOCK",
            Mode::Search { .. } => "SEARCH",
            Mode::CommandLine => "COMMAND",
            Mode::Hint => "HINT",
        }
    }
}

/// Shape of a visual selection.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum SelectionKind {
    Char,
    Line,
    Block,
}

/// A visual selection. `anchor` and `cursor` are both inclusive.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Selection {
    pub kind: SelectionKind,
    pub anchor: GridPos,
    pub cursor: GridPos,
    /// `$` was pressed: in `Block` mode every row extends to its own end; in
    /// `Char` mode the selection includes the end-of-line newline.
    pub block_to_eol: bool,
}

impl Selection {
    /// `(start, end)` ordered by grid position.
    pub fn ordered(&self) -> (GridPos, GridPos) {
        if self.anchor <= self.cursor {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        }
    }
}

/// Pane-layout commands issued from `<C-w>` in Normal mode.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PaneCmd {
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    SplitHorizontal,
    SplitVertical,
    Close,
    Zoom,
    Equalize,
}

/// Commands executed by the host after accepting the command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExCmd {
    ShellFilter {
        cmd: String,
        selection: Option<Selection>,
    },
    TabNew,
    TabNext,
    TabPrev,
    TabClose,
    WriteFile(String),
    Split,
    Vsplit,
    Quit,
    SetTheme(String),
    SetOption {
        key: String,
        value: Option<String>,
    },
    SaveSession(String),
    LoadSession(String),
    Clear,
    NoHlSearch,
}

/// Side effects the host (`viminal-app`) must apply after a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Encode this key and send it to the PTY.
    PassThrough(VimKey),
    /// The engine switched mode.
    EnterMode(Mode),
    /// The Vim cursor moved.
    MoveCursor(GridPos),
    /// Scroll the viewport by this many rows (positive = towards newer output).
    ScrollLines(isize),
    /// Scroll the viewport so this row is the top visible row.
    ScrollToLine(LineId),
    /// Re-attach the viewport to the live bottom of the terminal.
    SnapToBottom,
    /// Replace the highlighted selection.
    SetSelection(Option<Selection>),
    /// Text was yanked into `register` (`'+'`/`'*'` mean the system clipboard).
    Yank {
        register: char,
        text: String,
        linewise: bool,
    },
    /// Bracketed-paste this text into the live shell prompt.
    PasteToPrompt(String),
    /// Open a URL or `path:line:col`.
    OpenTarget(String),
    PaneCommand(PaneCmd),
    ExCommand(ExCmd),
    /// Search query changed (highlight matches); empty query clears highlights.
    SearchUpdate {
        query: String,
        backward: bool,
    },
    /// `n` (`reverse == false`) / `N` (`reverse == true`) was executed.
    SearchNext {
        reverse: bool,
    },
    StatusMessage(String),
    Bell,
}
