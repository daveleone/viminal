//! The [`VimEngine`] state machine: Terminal passthrough, the composable
//! Normal/Visual grammar, Search and Command-line input.

use crate::effect::{Effect, ExCmd, Mode, PaneCmd, Selection, SelectionKind};
use crate::extract;
use crate::marks::{JumpList, Marks};
use crate::motion::{self, FindKind, MotionKind};
use crate::registers::{RegisterContent, Registers};
use crate::search::{self, Query};
use crate::text::{Doc, TextPos, clamp_and_normalize, row_content_len};
use crate::textobj::{self, ObjRange};
use crate::types::{GridPos, LineId, TextSource};
use crate::zones;
use crate::{KeyCode, KeyMod, KeymapMatch, KeymapTrie, VimKey};

/// Counts are clamped to this value to keep fuzzed inputs from hanging.
pub const MAX_COUNT: usize = 100_000;

/// Assumed viewport height until the host calls [`VimEngine::set_viewport`].
const DEFAULT_ROWS: usize = 24;

/// Cap for `gp` repetition output.
const MAX_PASTE_BYTES: usize = 1 << 20;

/// Tunable engine behaviour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineOptions {
    /// Unnamed yanks also go to (and are reported as) the `+` clipboard register.
    pub clipboard_unnamedplus: bool,
    /// Searches wrap around the scrollback ends.
    pub wrapscan: bool,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            clipboard_unnamedplus: true,
            wrapscan: true,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Operator {
    Yank,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
enum Awaiting {
    #[default]
    Nothing,
    Register,
    Find(FindKind),
    G,
    Bracket(char),
    Object {
        around: bool,
    },
    SetMark,
    JumpMark {
        exact: bool,
    },
    CtrlW,
    CtrlBackslash,
}

/// Stage-2 grammar state: `{register, count1, operator, count2, awaiting}`.
#[derive(Clone, Debug, Default)]
struct Pending {
    register: Option<char>,
    /// Count typed before a `"x` register prefix (multiplied in).
    count0: Option<usize>,
    count1: Option<usize>,
    operator: Option<Operator>,
    count2: Option<usize>,
    awaiting: Awaiting,
}

impl Pending {
    fn count_active(&self) -> bool {
        if self.operator.is_some() {
            self.count2.is_some()
        } else {
            self.count1.is_some()
        }
    }

    fn has_count(&self) -> bool {
        self.count0.is_some() || self.count1.is_some() || self.count2.is_some()
    }

    fn count(&self) -> usize {
        [self.count0, self.count1, self.count2]
            .into_iter()
            .flatten()
            .fold(1usize, |acc, c| acc.saturating_mul(c))
            .clamp(1, MAX_COUNT)
    }

    fn push_digit(&mut self, d: usize) {
        let slot = if self.operator.is_some() {
            &mut self.count2
        } else {
            &mut self.count1
        };
        *slot = Some(
            slot.unwrap_or(0)
                .saturating_mul(10)
                .saturating_add(d)
                .min(MAX_COUNT),
        );
    }
}

/// Sticky column for vertical motions.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Desired {
    Col(usize),
    Eol,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct VisualState {
    kind: SelectionKind,
    anchor: GridPos,
}

#[derive(Clone, Debug)]
struct SearchInput {
    buf: String,
    backward: bool,
    prev_mode: Mode,
    operator: Option<Operator>,
    register: Option<char>,
    count: usize,
}

const VISUAL_RANGE: &str = "'<,'>";

#[derive(Clone, Debug)]
struct CmdInput {
    selection: Option<Selection>,
    history_index: Option<usize>,
    draft: String,
    completions: Vec<String>,
    index: Option<usize>,
    buf: String,
    prev_mode: Mode,
}

impl CmdInput {
    fn complete(&mut self, reverse: bool) {
        const COMMANDS: &[&str] = &[
            "split",
            "vsplit",
            "tabnew",
            "tabnext",
            "tabprev",
            "tabclose",
            "theme",
            "write",
            "clear",
            "nohlsearch",
            "set",
            "save-session",
            "load-session",
            "quit",
        ];
        const THEMES: &[&str] = &[
            "tokyo-night",
            "gruvbox-dark",
            "catppuccin-mocha",
            "nord",
            "light",
        ];
        const OPTIONS: &[&str] = &[
            "wrapscan",
            "nowrapscan",
            "unnamedplus",
            "nounnamedplus",
            "fontsize=",
            "lineheight=",
            "theme=",
        ];
        let (prefix, choices) = if self.buf.starts_with("theme ") {
            ("theme ", THEMES)
        } else if self.buf.starts_with("set ") {
            ("set ", OPTIONS)
        } else {
            ("", COMMANDS)
        };
        if self.index.is_none() {
            self.completions = choices
                .iter()
                .filter(|name| name.starts_with(&self.buf[prefix.len()..]))
                .map(|s| s.to_string())
                .collect();
        }
        let n = self.completions.len();
        if n == 0 {
            return;
        }
        let i = if reverse {
            (self.index.unwrap_or(0) + n - 1) % n
        } else {
            self.index.map_or(0, |i| (i + 1) % n)
        };
        self.index = Some(i);
        self.buf.truncate(prefix.len());
        self.buf.push_str(&self.completions[i]);
        self.history_index = None;
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Up,
    Down,
    WordFwd(bool),
    WordBack(bool),
    WordEnd(bool),
    WordEndBack(bool),
    LineStart,
    /// `g0`: column 0 even on the live prompt row (crosses the prompt prefix).
    LineStartRaw,
    FirstNonBlank,
    LineEnd,
    LastNonBlank,
    NextLineStart,
    PrevLineStart,
    GotoFirst,
    GotoLast,
    ScreenTop,
    ScreenMiddle,
    ScreenBottom,
    Find(FindKind, char),
    RepeatFind(bool),
    HalfPageUp,
    HalfPageDown,
    PageUp,
    PageDown,
    PromptPrev,
    PromptNext,
    OutputPrev,
    OutputNext,
    ErrorPrev,
    ErrorNext,
    GotoInput,
    SearchNext(bool),
    Mark(char, bool),
}

/// Result of resolving a motion.
#[derive(Copy, Clone, Debug)]
struct MotionResult {
    target: GridPos,
    /// Stream position for charwise motions (may be a newline position).
    text: Option<TextPos>,
    kind: MotionKind,
    jump: bool,
    desired: Option<Desired>,
}

impl MotionResult {
    fn chars(doc: &Doc, p: TextPos, kind: MotionKind) -> Self {
        Self {
            target: doc.grid(p),
            text: Some(p),
            kind,
            jump: false,
            desired: None,
        }
    }

    fn lines(target: GridPos) -> Self {
        Self {
            target,
            text: None,
            kind: MotionKind::Linewise,
            jump: false,
            desired: None,
        }
    }

    fn jump(mut self) -> Self {
        self.jump = true;
        self
    }

    fn keep_col(mut self, d: Desired) -> Self {
        self.desired = Some(d);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    mode: Mode,
    cursor: GridPos,
    selection: Option<Selection>,
}

/// The Viminal Vim engine. Pure state machine: feed keys, apply [`Effect`]s.
#[derive(Clone, Debug)]
pub struct VimEngine {
    mode: Mode,
    cursor: GridPos,
    desired: Desired,
    visual: Option<VisualState>,
    last_visual: Option<Selection>,
    pending: Pending,
    repeat: Option<(Pending, VimKey)>,
    macros: std::collections::HashMap<char, Vec<VimKey>>,
    recording: Option<char>,
    last_macro: Option<char>,
    macro_prefix: Option<char>,
    showcmd: String,
    registers: Registers,
    marks: Marks,
    jumps: JumpList,
    last_jump_from: Option<GridPos>,
    last_find: Option<(FindKind, char)>,
    search_input: Option<SearchInput>,
    last_search: Option<(String, bool)>,
    cmd_input: Option<CmdInput>,
    cmd_history: Vec<String>,
    normal_map: KeymapTrie,
    visual_map: KeymapTrie,
    timeout: Option<Box<(VimEngine, Vec<Effect>)>>,
    strict: bool,
    term_prefix: bool,
    entered_from_tui: bool,
    viewport_top: Option<LineId>,
    viewport_rows: usize,
    clamped_to_oldest: bool,
    options: EngineOptions,
}

impl Default for VimEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl VimEngine {
    pub fn new() -> Self {
        Self::with_options(EngineOptions::default())
    }

    pub fn with_options(options: EngineOptions) -> Self {
        Self {
            mode: Mode::Terminal,
            cursor: GridPos::default(),
            desired: Desired::Col(0),
            visual: None,
            last_visual: None,
            pending: Pending::default(),
            repeat: None,
            macros: Default::default(),
            recording: None,
            last_macro: None,
            macro_prefix: None,
            showcmd: String::new(),
            registers: Registers::default(),
            marks: Marks::default(),
            jumps: JumpList::default(),
            last_jump_from: None,
            last_find: None,
            search_input: None,
            last_search: None,
            cmd_input: None,
            cmd_history: Vec::new(),
            normal_map: KeymapTrie::new(),
            visual_map: KeymapTrie::new(),
            timeout: None,
            strict: false,
            term_prefix: false,
            entered_from_tui: false,
            viewport_top: None,
            viewport_rows: DEFAULT_ROWS,
            clamped_to_oldest: false,
            options,
        }
    }

    // ------------------------------------------------------------------
    // Accessors
    // ------------------------------------------------------------------

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn cursor(&self) -> GridPos {
        self.cursor
    }

    /// The active visual selection (kept while a search is typed from Visual).
    pub fn selection(&self) -> Option<Selection> {
        self.visual.map(|v| Selection {
            kind: v.kind,
            anchor: v.anchor,
            cursor: self.cursor,
            block_to_eol: self.desired == Desired::Eol,
        })
    }

    /// Pending keys for the statusline `showcmd` area (e.g. `"a2y`).
    pub fn showcmd(&self) -> &str {
        &self.showcmd
    }

    /// Whether the `<C-\><C-p>` strict passthrough lock is engaged.
    pub fn strict_passthrough(&self) -> bool {
        self.strict
    }

    /// The query being typed in Search mode, otherwise the last search.
    pub fn search_query(&self) -> Option<&str> {
        match &self.search_input {
            Some(s) => Some(&s.buf),
            None => self.last_search.as_ref().map(|(q, _)| q.as_str()),
        }
    }

    pub fn command_completions(&self) -> &[String] {
        self.cmd_input
            .as_ref()
            .map_or(&[], |input| input.completions.as_slice())
    }

    pub fn command_completion_index(&self) -> Option<usize> {
        self.cmd_input.as_ref()?.index
    }

    /// The host should restart its prefix timer while this is true.
    pub fn has_pending_keymap(&self) -> bool {
        self.timeout.is_some()
    }

    pub fn set_keymaps(&mut self, normal: KeymapTrie, visual: KeymapTrie) {
        self.normal_map = normal;
        self.visual_map = visual;
        self.cancel_mapping();
        self.update_showcmd();
    }

    fn cancel_mapping(&mut self) {
        self.timeout = None;
        self.normal_map.reset();
        self.visual_map.reset();
    }

    /// The `:` command being typed.
    pub fn command_line(&self) -> Option<&str> {
        self.cmd_input.as_ref().map(|c| c.buf.as_str())
    }

    /// Whether Normal mode was entered while a TUI owned the screen.
    pub fn entered_from_tui(&self) -> bool {
        self.entered_from_tui
    }

    /// Whether the last eviction reconciliation clamped state onto the
    /// oldest surviving row (statusline `[oldest]` indicator).
    pub fn clamped_to_oldest(&self) -> bool {
        self.clamped_to_oldest
    }

    pub fn options(&self) -> &EngineOptions {
        &self.options
    }

    pub fn options_mut(&mut self) -> &mut EngineOptions {
        &mut self.options
    }

    pub fn registers(&self) -> &Registers {
        &self.registers
    }

    /// Write a register (e.g. sync `+` from the OS clipboard before `"+gp`).
    pub fn set_register(&mut self, name: char, content: RegisterContent) {
        self.registers.set(name, content);
    }

    pub fn mark(&self, name: char) -> Option<GridPos> {
        self.marks.get(name)
    }

    pub fn jumplist(&self) -> &JumpList {
        &self.jumps
    }

    /// Tell the engine which rows are visible (`H`/`M`/`L`, `<C-d>`, ...).
    pub fn set_viewport(&mut self, top: LineId, rows: usize) {
        self.viewport_top = Some(top);
        self.viewport_rows = rows.max(1);
    }

    /// Text covered by `sel`.
    pub fn extract_selection_text(&self, source: &dyn TextSource, sel: &Selection) -> String {
        extract::selection_text(source, sel)
    }

    // ------------------------------------------------------------------
    // Mode transitions
    // ------------------------------------------------------------------

    /// Enter Normal mode with the cursor on the live terminal cursor.
    pub fn enter_normal(&mut self, source: &dyn TextSource) -> Vec<Effect> {
        self.enter_normal_at(source, source.live_cursor())
    }

    /// Enter Normal mode on the row directly above the live terminal cursor
    /// (at the live cursor's column, clamped to that row), e.g. when `k` is pressed at
    /// the shell prompt. On the first surviving row the cursor stays on the
    /// live cursor's row.
    pub fn enter_normal_above_prompt(&mut self, source: &dyn TextSource) -> Vec<Effect> {
        let live = source.live_cursor();
        let first = source.line_bounds().map_or(live.line, |b| *b.start());
        let line = if live.line > first {
            live.line.prev()
        } else {
            live.line
        };
        self.enter_normal_at(source, GridPos::new(line, live.col))
    }

    fn enter_normal_at(&mut self, source: &dyn TextSource, pos: GridPos) -> Vec<Effect> {
        self.cancel_mapping();
        let had_sel = self.visual.is_some();
        self.mode = Mode::Normal;
        self.macro_prefix = None;
        self.pending = Pending::default();
        self.visual = None;
        self.search_input = None;
        self.cmd_input = None;
        self.term_prefix = false;
        self.viewport_top = None;
        self.cursor = clamp_and_normalize(source, pos, false);
        self.desired = Desired::Col(self.cursor.col);
        self.update_showcmd();
        let mut fx = vec![
            Effect::EnterMode(Mode::Normal),
            Effect::MoveCursor(self.cursor),
        ];
        if had_sel {
            fx.push(Effect::SetSelection(None));
        }
        fx
    }

    /// Return to Terminal (passthrough) mode and re-attach the viewport.
    pub fn enter_terminal(&mut self) -> Vec<Effect> {
        let had_sel = self.visual.is_some();
        self.reset_to_terminal();
        let mut fx = vec![Effect::EnterMode(Mode::Terminal)];
        if had_sel {
            fx.push(Effect::SetSelection(None));
        }
        fx.push(Effect::SnapToBottom);
        fx
    }

    fn reset_to_terminal(&mut self) {
        self.cancel_mapping();
        self.mode = Mode::Terminal;
        self.recording = None;
        self.macro_prefix = None;
        self.pending = Pending::default();
        self.visual = None;
        self.search_input = None;
        self.cmd_input = None;
        self.term_prefix = false;
        self.entered_from_tui = false;
        self.viewport_top = None;
        self.update_showcmd();
    }

    /// Enter Hint mode (labels are managed by the host).
    pub fn enter_hint(&mut self) -> Vec<Effect> {
        if self.mode == Mode::Terminal {
            return vec![Effect::Bell];
        }
        self.visual = None;
        self.macro_prefix = None;
        self.pending = Pending::default();
        self.cancel_mapping();
        self.cmd_input = None;
        self.mode = Mode::Hint;
        self.update_showcmd();
        vec![Effect::EnterMode(Mode::Hint), Effect::SetSelection(None)]
    }

    /// Called by the host when a pending prefix times out (`timeoutlen`).
    /// In Terminal mode a withheld `<C-\>` is flushed to the PTY.
    pub fn flush_timeout(&mut self) -> Vec<Effect> {
        if let Some(timeout) = self.timeout.take() {
            let (next, fx) = *timeout;
            *self = next;
            return fx;
        }
        if self.mode == Mode::Terminal && self.term_prefix {
            self.term_prefix = false;
            self.update_showcmd();
            return vec![Effect::PassThrough(VimKey::ctrl('\\'))];
        }
        Vec::new()
    }

    /// Place the Vim cursor (e.g. mouse click in Normal mode).
    pub fn set_cursor(&mut self, source: &dyn TextSource, pos: GridPos) -> Vec<Effect> {
        self.cancel_mapping();
        if self.mode == Mode::Terminal {
            return Vec::new();
        }
        let before = self.snapshot();
        self.cursor = clamp_and_normalize(source, pos, false);
        self.desired = Desired::Col(self.cursor.col);
        let doc = Doc::new(source);
        self.finish(before, Vec::new(), &doc)
    }

    // ------------------------------------------------------------------
    // Eviction
    // ------------------------------------------------------------------

    /// Clamp all `LineId`-keyed state into the surviving scrollback.
    pub fn reconcile_eviction(&mut self, source: &dyn TextSource) {
        let Some(bounds) = source.line_bounds() else {
            return;
        };
        let (oldest, newest) = (*bounds.start(), *bounds.end());
        let mut clamped = false;
        if self.mode != Mode::Terminal {
            if self.cursor.line < oldest {
                self.cursor = clamp_and_normalize(source, GridPos::new(oldest, 0), false);
                clamped = true;
            } else if self.cursor.line > newest {
                self.cursor = clamp_and_normalize(source, self.cursor, false);
            }
        }
        if let Some(v) = &mut self.visual {
            if v.anchor.line < oldest {
                v.anchor = GridPos::new(oldest, 0);
                clamped = true;
            } else if v.anchor.line > newest {
                v.anchor = GridPos::new(newest, 0);
            }
        }
        if let Some(top) = self.viewport_top
            && top < oldest
        {
            self.viewport_top = Some(oldest);
            clamped = true;
        }
        if let Some(p) = self.last_jump_from
            && p.line < oldest
        {
            self.last_jump_from = None;
        }
        if let Some(s) = self.last_visual
            && (s.anchor.line < oldest || s.cursor.line < oldest)
        {
            self.last_visual = None;
        }
        self.marks.prune(oldest);
        self.jumps.prune(oldest);
        if clamped {
            self.clamped_to_oldest = true;
        } else if self.cursor.line > oldest {
            self.clamped_to_oldest = false;
        }
    }

    // ------------------------------------------------------------------
    // Key dispatch
    // ------------------------------------------------------------------

    pub fn recording_register(&self) -> Option<char> {
        self.recording
    }

    pub fn extract_all_text(&self, source: &dyn TextSource) -> String {
        let Some(bounds) = source.line_bounds() else {
            return String::new();
        };
        let mut row = *bounds.start();
        let mut text = String::new();
        // Stream the rows so a large export does not retain every position map.
        while let Some(line) = crate::LogicalLine::at(source, row) {
            text.extend(line.chars);
            if line.last >= *bounds.end() {
                break;
            }
            text.push('\n');
            row = line.last.next();
        }
        text
    }

    /// Feed one key. `tui_active` is the in-band TUI detection result
    /// (alt-screen / app cursor / kitty keyboard / mouse reporting).
    pub fn handle_key(
        &mut self,
        key: VimKey,
        source: &dyn TextSource,
        tui_active: bool,
    ) -> Vec<Effect> {
        self.mapped_key(key, source, tui_active, 0)
    }

    fn active_map(&mut self) -> Option<&mut KeymapTrie> {
        match self.mode {
            Mode::Normal => Some(&mut self.normal_map),
            mode if mode.is_visual() => Some(&mut self.visual_map),
            _ => None,
        }
    }

    fn mapped_key(
        &mut self,
        key: VimKey,
        source: &dyn TextSource,
        tui_active: bool,
        depth: usize,
    ) -> Vec<Effect> {
        self.timeout = None;
        if depth < 4
            && let Some(map) = self.active_map().filter(|map| !map.is_empty())
        {
            if !map.pending_keys().is_empty() && !map.accepts(key) {
                let keys = map.flush_timeout();
                let mut fx = self.expand(keys, source, tui_active);
                fx.extend(self.mapped_key(key, source, tui_active, depth + 1));
                return fx;
            }
            match map.feed(key) {
                KeymapMatch::None => {}
                KeymapMatch::Matched(keys) => return self.expand(keys, source, tui_active),
                KeymapMatch::Pending => {
                    // The timer callback has no TextSource. Resolve against the
                    // current grid, committing only if the prefix expires.
                    let mut next = self.clone();
                    let keys = next.active_map().unwrap().flush_timeout();
                    let fx = next.expand(keys, source, tui_active);
                    self.timeout = Some(Box::new((next, fx)));
                    self.update_showcmd();
                    for key in self
                        .normal_map
                        .pending_keys()
                        .iter()
                        .chain(self.visual_map.pending_keys())
                    {
                        self.showcmd.push_str(&key.showcmd_repr());
                    }
                    return Vec::new();
                }
            }
        }
        self.dispatch(key, source, tui_active, 0, &mut 10_000)
    }

    // RHS keys bypass mapping lookup, including macro playback.
    fn expand(
        &mut self,
        keys: Vec<VimKey>,
        source: &dyn TextSource,
        tui_active: bool,
    ) -> Vec<Effect> {
        self.update_showcmd();
        let mut remaining = 10_000;
        let mut fx = Vec::new();
        for key in keys {
            fx.extend(self.dispatch(key, source, tui_active, 0, &mut remaining));
        }
        fx
    }

    fn dispatch(
        &mut self,
        key: VimKey,
        source: &dyn TextSource,
        tui_active: bool,
        depth: usize,
        remaining: &mut usize,
    ) -> Vec<Effect> {
        self.reconcile_eviction(source);
        let command = self.mode == Mode::Normal
            && self.pending.awaiting == Awaiting::Nothing
            && self.pending.operator.is_none();
        let ch = key.plain_char();
        if depth == 0
            && let Some(reg) = self.recording
        {
            if command && self.macro_prefix.is_none() && ch == Some('q') {
                self.recording = None;
                self.pending = Pending::default();
                self.update_showcmd();
                return Vec::new();
            }
            self.macros.entry(reg).or_default().push(key);
        }
        if command {
            if let Some(prefix) = self.macro_prefix.take() {
                let count = self.pending.count();
                self.pending = Pending::default();
                self.update_showcmd();
                if key.is_escape() {
                    return Vec::new();
                }
                let register = if prefix == '@' && ch == Some('@') {
                    self.last_macro
                } else {
                    ch.filter(char::is_ascii_lowercase)
                };
                let Some(reg) = register else {
                    return vec![Effect::Bell];
                };
                if prefix == 'q' {
                    self.recording = Some(reg);
                    self.macros.insert(reg, Vec::new());
                    return Vec::new();
                }
                if depth >= 8 {
                    *remaining = 0;
                    return vec![Effect::Bell];
                }
                let Some(keys) = self.macros.get(&reg).filter(|keys| !keys.is_empty()) else {
                    return vec![Effect::Bell];
                };
                let len = keys.len();
                self.last_macro = Some(reg);
                let mut out = Vec::new();
                for _ in 0..count {
                    for i in 0..len {
                        if *remaining == 0 {
                            self.pending = Pending::default();
                            self.macro_prefix = None;
                            self.update_showcmd();
                            if !out.ends_with(&[Effect::Bell]) {
                                out.push(Effect::Bell);
                            }
                            return out;
                        }
                        *remaining -= 1;
                        let next = self.macros[&reg][i];
                        out.extend(self.dispatch(next, source, tui_active, depth + 1, remaining));
                    }
                }
                self.last_macro = Some(reg);
                return out;
            }
            if ch == Some('@') || (depth == 0 && ch == Some('q')) {
                self.macro_prefix = ch;
                self.update_showcmd();
                return Vec::new();
            }
        }
        if self.mode == Mode::Terminal {
            let fx = self.terminal_key(key, source, tui_active);
            self.update_showcmd();
            return fx;
        }
        let doc = Doc::new(source);
        if doc.bounds().is_none() {
            return vec![Effect::Bell];
        }
        let before = self.snapshot();
        let mut fx = Vec::new();
        match self.mode {
            Mode::Search { .. } => self.search_key(key, &doc, &mut fx),
            Mode::CommandLine => self.cmdline_key(key, &doc, &mut fx),
            Mode::Hint => {
                if key.is_escape() {
                    self.mode = Mode::Normal;
                } else {
                    fx.push(Effect::Bell);
                }
            }
            _ => {
                // Save the parsed prefix and final key, so repeat resolves
                // motions and register contents at the current cursor.
                let mut key = key;
                if command && ch == Some('.') {
                    let Some((pending, last)) = self.repeat.clone() else {
                        self.pending = Pending::default();
                        return self.finish(before, vec![Effect::Bell], &doc);
                    };
                    self.pending = pending;
                    key = last;
                }
                let prefix = self.pending.clone();
                if self.normal_key(key, &doc, &mut fx) {
                    if before.mode == Mode::Normal
                        && fx
                            .iter()
                            .any(|e| matches!(e, Effect::Yank { .. } | Effect::PasteToPrompt(_)))
                    {
                        self.repeat = Some((prefix, key));
                    }
                    self.pending = Pending::default();
                }
            }
        }
        self.finish(before, fx, &doc)
    }

    fn terminal_key(
        &mut self,
        key: VimKey,
        source: &dyn TextSource,
        tui_active: bool,
    ) -> Vec<Effect> {
        let is_prefix = key.ctrl_char() == Some('\\');
        if self.term_prefix {
            self.term_prefix = false;
            match key.ctrl_char() {
                Some('p') => {
                    self.strict = !self.strict;
                    let msg = if self.strict {
                        "-- STRICT PASSTHROUGH -- (<C-\\><C-p> to release)"
                    } else {
                        "strict passthrough off"
                    };
                    return vec![Effect::StatusMessage(msg.into())];
                }
                Some('n') if !self.strict => {
                    let fx = self.enter_normal(source);
                    self.entered_from_tui = tui_active;
                    return fx;
                }
                _ => {}
            }
            let mut fx = vec![Effect::PassThrough(VimKey::ctrl('\\'))];
            if is_prefix {
                self.term_prefix = true;
            } else {
                fx.push(Effect::PassThrough(key));
            }
            return fx;
        }
        if is_prefix {
            self.term_prefix = true;
            return Vec::new();
        }
        vec![Effect::PassThrough(key)]
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            mode: self.mode,
            cursor: self.cursor,
            selection: self.selection(),
        }
    }

    fn finish(&mut self, before: Snapshot, fx: Vec<Effect>, doc: &Doc) -> Vec<Effect> {
        let mut out = Vec::with_capacity(fx.len() + 3);
        if self.mode != before.mode {
            out.push(Effect::EnterMode(self.mode));
        }
        out.extend(fx);
        if self.mode == Mode::Terminal {
            if before.selection.is_some() {
                out.push(Effect::SetSelection(None));
            }
        } else {
            if self.cursor != before.cursor {
                out.push(Effect::MoveCursor(self.cursor));
                self.follow_cursor(doc, &mut out);
            }
            let sel = self.selection();
            if sel != before.selection {
                out.push(Effect::SetSelection(sel));
            }
        }
        self.update_showcmd();
        out
    }

    fn update_showcmd(&mut self) {
        let p = &self.pending;
        let mut s = String::new();
        if self.mode == Mode::Terminal {
            if self.term_prefix {
                s.push_str("^\\");
            }
            self.showcmd = s;
            return;
        }
        if let Some(c) = p.count0 {
            s.push_str(&c.to_string());
        }
        if let Some(r) = p.register {
            s.push('"');
            s.push(r);
        }
        if let Some(c) = p.count1 {
            s.push_str(&c.to_string());
        }
        if p.operator.is_some() {
            s.push('y');
        }
        if let Some(c) = p.count2 {
            s.push_str(&c.to_string());
        }
        match p.awaiting {
            Awaiting::Nothing => {}
            Awaiting::Register => s.push('"'),
            Awaiting::Find(k) => s.push(match k {
                FindKind::Forward => 'f',
                FindKind::Backward => 'F',
                FindKind::TillForward => 't',
                FindKind::TillBackward => 'T',
            }),
            Awaiting::G => s.push('g'),
            Awaiting::Bracket(b) => s.push(b),
            Awaiting::Object { around } => s.push(if around { 'a' } else { 'i' }),
            Awaiting::SetMark => s.push('m'),
            Awaiting::JumpMark { exact } => s.push(if exact { '`' } else { '\'' }),
            Awaiting::CtrlW => s.push_str("^W"),
            Awaiting::CtrlBackslash => s.push_str("^\\"),
        }
        if let Some(prefix) = self.macro_prefix {
            s.push(prefix);
        }
        self.showcmd = s;
    }

    // ------------------------------------------------------------------
    // Viewport bookkeeping
    // ------------------------------------------------------------------

    /// `(top, rows)` of the viewport, clamped into the scrollback.
    fn view(&self, doc: &Doc) -> (LineId, usize) {
        let rows = self.viewport_rows.max(1);
        let Some((s, e)) = doc.bounds() else {
            return (LineId(0), rows);
        };
        let max_top = LineId(e.0.saturating_sub(rows as u64 - 1)).max(s);
        let top = self.viewport_top.unwrap_or(max_top).clamp(s, max_top);
        (top, rows)
    }

    fn view_bottom(&self, doc: &Doc) -> LineId {
        let (top, rows) = self.view(doc);
        let e = doc.bounds().map(|b| b.1).unwrap_or(top);
        LineId(top.0.saturating_add(rows as u64 - 1)).min(e)
    }

    fn follow_cursor(&mut self, doc: &Doc, out: &mut Vec<Effect>) {
        let (top, rows) = self.view(doc);
        let bottom = LineId(top.0.saturating_add(rows as u64 - 1));
        let new_top = if self.cursor.line < top {
            self.cursor.line
        } else if self.cursor.line > bottom {
            LineId(self.cursor.line.0 - (rows as u64 - 1))
        } else {
            return;
        };
        self.viewport_top = Some(new_top);
        out.push(Effect::ScrollToLine(new_top));
    }

    /// Scroll the viewport by `delta` rows; returns the applied delta.
    fn scroll_view(&mut self, doc: &Doc, delta: isize) -> isize {
        let Some((s, e)) = doc.bounds() else {
            return 0;
        };
        let (top, rows) = self.view(doc);
        let max_top = LineId(e.0.saturating_sub(rows as u64 - 1)).max(s);
        let new_top = top.offset(delta).clamp(s, max_top);
        self.viewport_top = Some(new_top);
        new_top.0 as isize - top.0 as isize
    }

    // ------------------------------------------------------------------
    // Normal / Visual grammar
    // ------------------------------------------------------------------

    fn in_visual(&self) -> bool {
        self.mode.is_visual() && self.visual.is_some()
    }

    fn normalize(&self, doc: &Doc, pos: GridPos) -> GridPos {
        clamp_and_normalize(doc.src, pos, false)
    }

    /// Returns `true` when the command is complete (pending state resets).
    fn normal_key(&mut self, key: VimKey, doc: &Doc, fx: &mut Vec<Effect>) -> bool {
        let awaiting = std::mem::take(&mut self.pending.awaiting);
        if awaiting != Awaiting::Nothing {
            return self.awaited_key(awaiting, key, doc, fx);
        }

        if key.is_escape() {
            if self.in_visual() {
                self.exit_visual();
            }
            return true;
        }

        if let Some(c) = key.ctrl_char() {
            return self.ctrl_key(c, doc, fx);
        }

        let named = match key.code {
            KeyCode::Left => Some(Motion::Left),
            KeyCode::Right => Some(Motion::Right),
            KeyCode::Up => Some(Motion::Up),
            KeyCode::Down => Some(Motion::Down),
            KeyCode::Home => Some(Motion::LineStart),
            KeyCode::End => Some(Motion::LineEnd),
            KeyCode::PageUp => Some(Motion::PageUp),
            KeyCode::PageDown => Some(Motion::PageDown),
            KeyCode::Backspace => Some(Motion::Left),
            _ => None,
        };
        if let Some(m) = named {
            return self.run_motion(m, doc, fx);
        }
        if key.is_plain(KeyCode::Enter) {
            return self.enter_key(doc, fx);
        }
        if key.is_plain(KeyCode::Tab) {
            return self.jump_newer(doc, fx);
        }

        let Some(c) = key.plain_char() else {
            fx.push(Effect::Bell);
            return true;
        };

        if c.is_ascii_digit() && (c != '0' || self.pending.count_active()) {
            self.pending.push_digit(c as usize - '0' as usize);
            return false;
        }

        let op = self.pending.operator;
        let visual = self.in_visual();
        match c {
            '"' if op.is_none() => {
                if let Some(c1) = self.pending.count1.take() {
                    let c0 = self.pending.count0.unwrap_or(1);
                    self.pending.count0 = Some(c0.saturating_mul(c1).min(MAX_COUNT));
                }
                self.pending.awaiting = Awaiting::Register;
                false
            }
            'y' => {
                if visual {
                    self.yank_visual(doc, fx, false);
                    true
                } else if op == Some(Operator::Yank) {
                    self.yank_lines(doc, fx);
                    true
                } else {
                    self.pending.operator = Some(Operator::Yank);
                    false
                }
            }
            'Y' if op.is_none() => {
                if visual {
                    self.yank_visual(doc, fx, true);
                    true
                } else {
                    // Neovim default: `Y` is `y$`.
                    self.pending.operator = Some(Operator::Yank);
                    self.run_motion(Motion::LineEnd, doc, fx)
                }
            }
            'i' | 'a' if op.is_some() || visual => {
                self.pending.awaiting = Awaiting::Object { around: c == 'a' };
                false
            }
            'i' | 'a' | 'I' | 'A' if op.is_none() && !visual => {
                self.reset_to_terminal();
                fx.push(Effect::SnapToBottom);
                true
            }
            'v' | 'V' if op.is_none() => {
                let kind = if c == 'v' {
                    SelectionKind::Char
                } else {
                    SelectionKind::Line
                };
                self.toggle_visual(kind);
                true
            }
            'o' | 'O' if visual => {
                self.swap_visual_ends(doc, c == 'O');
                true
            }
            'g' => {
                self.pending.awaiting = Awaiting::G;
                false
            }
            '[' | ']' => {
                self.pending.awaiting = Awaiting::Bracket(c);
                false
            }
            'f' | 'F' | 't' | 'T' => {
                self.pending.awaiting = Awaiting::Find(match c {
                    'f' => FindKind::Forward,
                    'F' => FindKind::Backward,
                    't' => FindKind::TillForward,
                    _ => FindKind::TillBackward,
                });
                false
            }
            'm' if op.is_none() => {
                self.pending.awaiting = Awaiting::SetMark;
                false
            }
            '\'' | '`' => {
                self.pending.awaiting = Awaiting::JumpMark { exact: c == '`' };
                false
            }
            '/' | '?' => {
                self.start_search(c == '?');
                true
            }
            ':' if op.is_none() => {
                let selection = self.selection();
                if visual {
                    self.exit_visual();
                }
                self.cmd_input = Some(CmdInput {
                    selection,
                    draft: String::new(),
                    history_index: None,
                    completions: Vec::new(),
                    index: None,
                    buf: if selection.is_some() {
                        VISUAL_RANGE.into()
                    } else {
                        String::new()
                    },
                    prev_mode: self.mode,
                });
                self.mode = Mode::CommandLine;
                true
            }
            '*' | '#' => self.star_search(c == '#', doc, fx),
            _ => match normal_motion(c) {
                Some(m) => self.run_motion(m, doc, fx),
                None => {
                    // Mutating commands (d, c, x, p, ...) are invalid on the
                    // read-only scrollback.
                    fx.push(Effect::Bell);
                    true
                }
            },
        }
    }

    fn ctrl_key(&mut self, c: char, doc: &Doc, fx: &mut Vec<Effect>) -> bool {
        let op = self.pending.operator;
        match c {
            'v' if op.is_none() => {
                self.toggle_visual(SelectionKind::Block);
                true
            }
            'u' => self.run_motion(Motion::HalfPageUp, doc, fx),
            'd' => self.run_motion(Motion::HalfPageDown, doc, fx),
            'b' => self.run_motion(Motion::PageUp, doc, fx),
            'f' => self.run_motion(Motion::PageDown, doc, fx),
            'n' | 'j' => self.run_motion(Motion::Down, doc, fx),
            'p' => self.run_motion(Motion::Up, doc, fx),
            'h' => self.run_motion(Motion::Left, doc, fx),
            'e' | 'y' if op.is_none() => {
                let n = self.pending.count() as isize;
                let delta = self.scroll_view(doc, if c == 'e' { n } else { -n });
                if delta != 0 {
                    fx.push(Effect::ScrollLines(delta));
                }
                // Keep the cursor inside the viewport.
                let (top, _) = self.view(doc);
                let bottom = self.view_bottom(doc);
                let line = self.cursor.line.clamp(top, bottom);
                if line != self.cursor.line {
                    self.cursor = self.col_on_row(doc, line);
                }
                true
            }
            'o' if op.is_none() => {
                match self.jumps.back(self.cursor) {
                    Some(p) => self.cursor = self.normalize(doc, p),
                    None => fx.push(Effect::Bell),
                }
                true
            }
            'i' if op.is_none() => self.jump_newer(doc, fx),
            'w' if op.is_none() && self.mode == Mode::Normal => {
                self.pending.awaiting = Awaiting::CtrlW;
                false
            }
            '\\' => {
                self.pending.awaiting = Awaiting::CtrlBackslash;
                false
            }
            _ => {
                fx.push(Effect::Bell);
                true
            }
        }
    }

    fn jump_newer(&mut self, doc: &Doc, fx: &mut Vec<Effect>) -> bool {
        match self.jumps.forward() {
            Some(p) => self.cursor = self.normalize(doc, p),
            None => fx.push(Effect::Bell),
        }
        true
    }

    /// `<CR>`: on a historical command line, paste that command into the live
    /// prompt; elsewhere behave like `+`.
    fn enter_key(&mut self, doc: &Doc, fx: &mut Vec<Effect>) -> bool {
        if self.pending.operator.is_none() && !self.in_visual() {
            let zs = zones::sorted(doc.src);
            if let Some(i) = zones::containing(&zs, self.cursor.line)
                && i + 1 < zs.len()
                && let Some(input) = zs[i].input_start
                && let Some(last) = zones::command_last_row(doc.src, &zs, i)
                && self.cursor.line >= input.line
                && self.cursor.line <= last
                && let Some(ObjRange::Chars(a, b)) =
                    textobj::select(doc, self.cursor, 'c', false, 1)
            {
                fx.push(Effect::PasteToPrompt(doc.text(a, b, true)));
                return true;
            }
        }
        self.run_motion(Motion::NextLineStart, doc, fx)
    }

    fn awaited_key(
        &mut self,
        awaiting: Awaiting,
        key: VimKey,
        doc: &Doc,
        fx: &mut Vec<Effect>,
    ) -> bool {
        if key.is_escape() {
            return true;
        }
        let ch = key.plain_char();
        match awaiting {
            Awaiting::Nothing => true,
            Awaiting::Register => match ch {
                Some(r) if Registers::is_valid_name(r) => {
                    self.pending.register = Some(r);
                    false
                }
                _ => {
                    fx.push(Effect::Bell);
                    true
                }
            },
            Awaiting::Find(kind) => match ch {
                Some(c) => {
                    self.last_find = Some((kind, c));
                    self.run_motion(Motion::Find(kind, c), doc, fx)
                }
                None => {
                    fx.push(Effect::Bell);
                    true
                }
            },
            Awaiting::G => self.g_key(ch, doc, fx),
            Awaiting::Bracket(b) => {
                let m = match (b, ch) {
                    ('[', Some('[')) => Some(Motion::PromptPrev),
                    (']', Some(']')) => Some(Motion::PromptNext),
                    ('[', Some('o')) => Some(Motion::OutputPrev),
                    (']', Some('o')) => Some(Motion::OutputNext),
                    ('[', Some('e')) => Some(Motion::ErrorPrev),
                    (']', Some('e')) => Some(Motion::ErrorNext),
                    _ => None,
                };
                match m {
                    Some(m) => self.run_motion(m, doc, fx),
                    None => {
                        fx.push(Effect::Bell);
                        true
                    }
                }
            }
            Awaiting::Object { around } => {
                match ch {
                    Some(o) => self.apply_object(o, around, doc, fx),
                    None => fx.push(Effect::Bell),
                }
                true
            }
            Awaiting::SetMark => {
                match ch {
                    Some(m) if m.is_ascii_alphabetic() => self.marks.set(m, self.cursor),
                    _ => fx.push(Effect::Bell),
                }
                true
            }
            Awaiting::JumpMark { exact } => match ch {
                Some(m) if m.is_ascii_alphabetic() || m == '\'' || m == '`' => {
                    self.run_motion(Motion::Mark(m, exact), doc, fx)
                }
                _ => {
                    fx.push(Effect::Bell);
                    true
                }
            },
            Awaiting::CtrlW => {
                let c = ch.or(key.ctrl_char());
                let cmd = match (key.code, c) {
                    (KeyCode::Left, _) | (_, Some('h')) => Some(PaneCmd::FocusLeft),
                    (KeyCode::Down, _) | (_, Some('j')) => Some(PaneCmd::FocusDown),
                    (KeyCode::Up, _) | (_, Some('k')) => Some(PaneCmd::FocusUp),
                    (KeyCode::Right, _) | (_, Some('l')) => Some(PaneCmd::FocusRight),
                    (_, Some('s')) | (_, Some('S')) => Some(PaneCmd::SplitHorizontal),
                    (_, Some('v')) => Some(PaneCmd::SplitVertical),
                    (_, Some('c')) | (_, Some('q')) => Some(PaneCmd::Close),
                    (_, Some('z')) => Some(PaneCmd::Zoom),
                    (_, Some('=')) => Some(PaneCmd::Equalize),
                    _ => None,
                };
                match cmd {
                    Some(cmd) => fx.push(Effect::PaneCommand(cmd)),
                    None => fx.push(Effect::Bell),
                }
                true
            }
            Awaiting::CtrlBackslash => {
                // `<C-\><C-n>` in Normal mode: just cancel (Neovim behaviour).
                if key.ctrl_char() == Some('n') && self.in_visual() {
                    self.exit_visual();
                }
                true
            }
        }
    }

    fn g_key(&mut self, ch: Option<char>, doc: &Doc, fx: &mut Vec<Effect>) -> bool {
        let op = self.pending.operator;
        let m = match ch {
            Some('g') => Motion::GotoFirst,
            Some('e') => Motion::WordEndBack(false),
            Some('E') => Motion::WordEndBack(true),
            Some('_') => Motion::LastNonBlank,
            Some('i') => Motion::GotoInput,
            Some('j') => Motion::Down,
            Some('k') => Motion::Up,
            Some('0') => Motion::LineStartRaw,
            Some('^') => Motion::FirstNonBlank,
            Some('$') => Motion::LineEnd,
            Some(c @ ('t' | 'T')) if op.is_none() && !self.in_visual() => {
                fx.push(Effect::ExCommand(if c == 't' {
                    ExCmd::TabNext
                } else {
                    ExCmd::TabPrev
                }));
                return true;
            }
            Some(c @ ('p' | 'P')) if op.is_none() && !self.in_visual() => {
                self.paste_to_prompt(c == 'p', fx);
                return true;
            }
            Some('x') if op.is_none() => {
                self.open_target(doc, fx);
                return true;
            }
            Some('v') if op.is_none() => {
                self.reselect(doc, fx);
                return true;
            }
            _ => {
                fx.push(Effect::Bell);
                return true;
            }
        };
        self.run_motion(m, doc, fx)
    }

    // ------------------------------------------------------------------
    // Visual mode
    // ------------------------------------------------------------------

    fn visual_mode(kind: SelectionKind) -> Mode {
        match kind {
            SelectionKind::Char => Mode::Visual,
            SelectionKind::Line => Mode::VisualLine,
            SelectionKind::Block => Mode::VisualBlock,
        }
    }

    fn toggle_visual(&mut self, kind: SelectionKind) {
        match &mut self.visual {
            Some(v) if self.mode.is_visual() => {
                if v.kind == kind {
                    self.exit_visual();
                } else {
                    v.kind = kind;
                    self.mode = Self::visual_mode(kind);
                }
            }
            _ => {
                self.visual = Some(VisualState {
                    kind,
                    anchor: self.cursor,
                });
                self.desired = Desired::Col(self.cursor.col);
                self.mode = Self::visual_mode(kind);
            }
        }
    }

    fn exit_visual(&mut self) {
        if let Some(sel) = self.selection() {
            self.last_visual = Some(sel);
        }
        self.visual = None;
        if self.mode.is_visual() {
            self.mode = Mode::Normal;
        }
    }

    fn swap_visual_ends(&mut self, doc: &Doc, horizontal_only: bool) {
        let Some(v) = &mut self.visual else { return };
        if horizontal_only && v.kind == SelectionKind::Block {
            let (ac, cc) = (v.anchor.col, self.cursor.col);
            v.anchor.col = cc;
            self.cursor.col = ac;
            v.anchor = clamp_and_normalize(doc.src, v.anchor, true);
            self.cursor = clamp_and_normalize(doc.src, self.cursor, false);
        } else {
            std::mem::swap(&mut v.anchor, &mut self.cursor);
        }
        self.desired = Desired::Col(self.cursor.col);
    }

    fn reselect(&mut self, doc: &Doc, fx: &mut Vec<Effect>) {
        let Some(sel) = self.last_visual else {
            fx.push(Effect::Bell);
            return;
        };
        self.visual = Some(VisualState {
            kind: sel.kind,
            anchor: self.normalize(doc, sel.anchor),
        });
        self.cursor = self.normalize(doc, sel.cursor);
        self.desired = if sel.block_to_eol {
            Desired::Eol
        } else {
            Desired::Col(self.cursor.col)
        };
        self.mode = Self::visual_mode(sel.kind);
    }

    fn yank_visual(&mut self, doc: &Doc, fx: &mut Vec<Effect>, force_linewise: bool) {
        let Some(mut sel) = self.selection() else {
            return;
        };
        if force_linewise {
            sel.kind = SelectionKind::Line;
        }
        let text = extract::selection_text(doc.src, &sel);
        let linewise = sel.kind == SelectionKind::Line;
        let (start, _) = sel.ordered();
        let new_cursor = match sel.kind {
            SelectionKind::Char => start,
            SelectionKind::Line => GridPos::new(start.line, self.cursor.col),
            SelectionKind::Block => GridPos::new(start.line, sel.anchor.col.min(sel.cursor.col)),
        };
        self.yank(text, linewise, fx);
        self.exit_visual();
        self.cursor = self.normalize(doc, new_cursor);
        self.desired = Desired::Col(self.cursor.col);
    }

    // ------------------------------------------------------------------
    // Yank / paste
    // ------------------------------------------------------------------

    fn yank(&mut self, text: String, linewise: bool, fx: &mut Vec<Effect>) {
        let lines = if linewise {
            text.matches('\n').count()
        } else {
            0
        };
        if let Some((register, content)) = self.registers.record_yank(
            self.pending.register,
            text,
            linewise,
            self.options.clipboard_unnamedplus,
        ) {
            fx.push(Effect::Yank {
                register,
                text: content.text,
                linewise: content.linewise,
            });
        }
        if lines > 2 {
            fx.push(Effect::StatusMessage(format!("{lines} lines yanked")));
        }
    }

    /// `yy` / `Nyy`: `count` logical lines starting at the cursor.
    fn yank_lines(&mut self, doc: &Doc, fx: &mut Vec<Effect>) {
        let Some(mut l) = doc.line(self.cursor.line) else {
            fx.push(Effect::Bell);
            return;
        };
        let first = l.first;
        for _ in 1..self.pending.count() {
            match doc.next_line(&l) {
                Some(n) => l = n,
                None => break,
            }
        }
        let text = doc.lines_text(first, l.last);
        self.yank(text, true, fx);
    }

    fn paste_to_prompt(&mut self, return_to_terminal: bool, fx: &mut Vec<Effect>) {
        let name = self
            .pending
            .register
            .unwrap_or(if self.options.clipboard_unnamedplus {
                '+'
            } else {
                '"'
            });
        let content = self
            .registers
            .get(name)
            .or_else(|| self.registers.get('"'))
            .cloned();
        let Some(content) = content.filter(|c| !c.text.is_empty()) else {
            fx.push(Effect::StatusMessage(format!(
                "E353: Nothing in register {name}"
            )));
            fx.push(Effect::Bell);
            return;
        };
        let reps = self
            .pending
            .count()
            .min((MAX_PASTE_BYTES / content.text.len()).max(1));
        fx.push(Effect::PasteToPrompt(content.text.repeat(reps)));
        if return_to_terminal {
            self.reset_to_terminal();
            fx.push(Effect::SnapToBottom);
        }
    }

    /// `gx`: open the WORD under the cursor (URL or `path:line:col`).
    fn open_target(&mut self, doc: &Doc, fx: &mut Vec<Effect>) {
        let Some(ObjRange::Chars(a, b)) = textobj::select(doc, self.cursor, 'W', false, 1) else {
            fx.push(Effect::Bell);
            return;
        };
        let raw = doc.text(a, b, true);
        let target = raw
            .trim_matches(|c: char| {
                matches!(
                    c,
                    '<' | '>' | '(' | ')' | '"' | '\'' | '`' | '[' | ']' | ',' | ';'
                )
            })
            .trim_end_matches('.');
        if target.is_empty() || target.chars().all(char::is_whitespace) {
            fx.push(Effect::Bell);
        } else {
            fx.push(Effect::OpenTarget(target.to_string()));
        }
    }

    // ------------------------------------------------------------------
    // Text objects
    // ------------------------------------------------------------------

    fn apply_object(&mut self, obj: char, around: bool, doc: &Doc, fx: &mut Vec<Effect>) {
        let count = self.pending.count();
        let Some(range) = textobj::select(doc, self.cursor, obj, around, count) else {
            fx.push(Effect::Bell);
            return;
        };
        if self.pending.operator == Some(Operator::Yank) {
            match range {
                ObjRange::Chars(a, b) => {
                    let text = doc.text(a, b, true);
                    self.yank(text, false, fx);
                    self.cursor = self.normalize(doc, doc.grid(a));
                }
                ObjRange::Lines(first, last) => {
                    let text = doc.lines_text(first, last);
                    self.yank(text, true, fx);
                    let start = doc.line(first).map(|l| l.first).unwrap_or(first);
                    self.cursor = self.normalize(doc, GridPos::new(start, 0));
                }
            }
            self.desired = Desired::Col(self.cursor.col);
            return;
        }
        if !self.in_visual() {
            fx.push(Effect::Bell);
            return;
        }
        match range {
            ObjRange::Chars(a, b) => {
                let anchor = doc.grid(a);
                let cursor = doc.grid(b);
                if let Some(v) = &mut self.visual {
                    v.anchor = anchor;
                    if v.kind != SelectionKind::Char {
                        v.kind = SelectionKind::Char;
                        self.mode = Mode::Visual;
                    }
                }
                self.cursor = cursor;
            }
            ObjRange::Lines(first, last) => {
                if let Some(v) = &mut self.visual {
                    v.anchor = clamp_and_normalize(doc.src, GridPos::new(first, 0), false);
                    v.kind = SelectionKind::Line;
                }
                self.mode = Mode::VisualLine;
                self.cursor = self.normalize(doc, GridPos::new(last, 0));
            }
        }
        self.desired = Desired::Col(self.cursor.col);
    }

    // ------------------------------------------------------------------
    // Motions
    // ------------------------------------------------------------------

    fn run_motion(&mut self, m: Motion, doc: &Doc, fx: &mut Vec<Effect>) -> bool {
        let count = self.pending.count();
        let has_count = self.pending.has_count();
        let op = self.pending.operator;
        let Some(res) = self.resolve_motion(m, count, has_count, op.is_some(), doc, fx) else {
            fx.push(Effect::Bell);
            return true;
        };
        match op {
            Some(Operator::Yank) => self.yank_motion(res, doc, fx),
            None => self.move_to(res, doc),
        }
        true
    }

    fn record_jump(&mut self) {
        self.jumps.push(self.cursor);
        self.last_jump_from = Some(self.cursor);
    }

    fn move_to(&mut self, res: MotionResult, doc: &Doc) {
        if res.jump {
            self.record_jump();
        }
        self.cursor = self.normalize(doc, res.target);
        self.desired = res.desired.unwrap_or(Desired::Col(self.cursor.col));
    }

    fn yank_motion(&mut self, res: MotionResult, doc: &Doc, fx: &mut Vec<Effect>) {
        if res.jump {
            self.record_jump();
        }
        match res.kind {
            MotionKind::Linewise => {
                let r0 = self.cursor.line.min(res.target.line);
                let r1 = self.cursor.line.max(res.target.line);
                let text = doc.lines_text(r0, r1);
                self.yank(text, true, fx);
                if res.target.line < self.cursor.line {
                    self.cursor = self.normalize(doc, GridPos::new(r0, self.cursor.col));
                }
            }
            kind => {
                let (Some(cur), Some(tgt)) = (
                    doc.pos_floor(self.cursor),
                    res.text.or_else(|| doc.pos_floor(res.target)),
                ) else {
                    fx.push(Effect::Bell);
                    return;
                };
                let (a, mut b) = if cur <= tgt { (cur, tgt) } else { (tgt, cur) };
                let inclusive = kind == MotionKind::Inclusive;
                if !inclusive
                    && b.idx == 0
                    && b.first > a.first
                    && let Some(bl) = doc.line(b.first)
                    && let Some(pl) = doc.prev_line(&bl)
                {
                    let al = doc.line(a.first);
                    if al.is_some_and(|l| a.idx <= l.first_non_blank()) {
                        // `:h exclusive-linewise` — starting at or before the
                        // first non-blank, the motion becomes linewise.
                        let text = doc.lines_text(a.first, pl.last);
                        self.yank(text, true, fx);
                        self.cursor = self.normalize(doc, doc.grid(a));
                        self.desired = Desired::Col(self.cursor.col);
                        return;
                    }
                    // `:h exclusive` — an exclusive end at column 0 moves to
                    // the end of the previous line (excluding its newline).
                    b = TextPos {
                        first: pl.first,
                        idx: pl.len(),
                    };
                }
                let text = doc.text(a, b, inclusive);
                if !text.is_empty() {
                    self.yank(text, false, fx);
                }
                self.cursor = self.normalize(doc, doc.grid(a));
            }
        }
        self.desired = Desired::Col(self.cursor.col);
    }

    /// Column for the cursor on `row` honouring the sticky desired column.
    fn col_on_row(&self, doc: &Doc, row: LineId) -> GridPos {
        let col = match self.desired {
            Desired::Col(c) => c,
            Desired::Eol => row_content_len(doc.src, row).saturating_sub(1),
        };
        self.normalize(doc, GridPos::new(row, col))
    }

    /// First non-blank of the logical line containing `row`.
    fn first_non_blank_of(&self, doc: &Doc, row: LineId) -> GridPos {
        match doc.line(row) {
            Some(l) => l.grid(l.first_non_blank()),
            None => GridPos::new(row, 0),
        }
    }

    /// Last row that has content, but never above the live cursor row.
    fn last_content_row(&self, doc: &Doc) -> LineId {
        let Some((s, e)) = doc.bounds() else {
            return LineId(0);
        };
        let live = doc.src.live_cursor().line.clamp(s, e);
        let mut row = e;
        let mut scanned = 0;
        while row > live && row > s && scanned < 4096 && row_content_len(doc.src, row) == 0 {
            row = row.prev();
            scanned += 1;
        }
        row
    }

    /// Start of the command input on the live prompt (`OSC 133;B` of the
    /// latest zone), when the cursor sits on that logical line at or after it.
    ///
    /// Backward horizontal motions clamp here so they never wander into the
    /// prompt prefix (`PS C:\path>`); `g0` deliberately crosses it.
    fn prompt_floor(&self, doc: &Doc, cur: TextPos) -> Option<TextPos> {
        if self.entered_from_tui {
            return None;
        }
        let start = zones::sorted(doc.src).last()?.input_start?;
        let (s, e) = doc.bounds()?;
        if start.line < s || start.line > e {
            return None;
        }
        let l = doc.line(start.line)?;
        if l.first != cur.first || l.is_empty() {
            return None;
        }
        // An empty input trims to the prompt's last character.
        let idx = l.index_ceil(start).min(l.len() - 1);
        (cur.idx >= idx).then_some(TextPos {
            first: l.first,
            idx,
        })
    }

    fn resolve_motion(
        &mut self,
        m: Motion,
        count: usize,
        has_count: bool,
        op_pending: bool,
        doc: &Doc,
        fx: &mut Vec<Effect>,
    ) -> Option<MotionResult> {
        let (bstart, bend) = doc.bounds()?;
        let cur = doc.pos_floor(self.cursor)?;
        let line = doc.line(self.cursor.line)?;
        let floor = self.prompt_floor(doc, cur);
        let min_idx = floor.map_or(0, |f| f.idx);
        let r = match m {
            Motion::Left => {
                if cur.idx <= min_idx {
                    return None;
                }
                let idx = cur.idx.saturating_sub(count).max(min_idx);
                MotionResult::chars(doc, TextPos { idx, ..cur }, MotionKind::Exclusive)
            }
            Motion::Right => {
                let max = if op_pending {
                    line.len()
                } else {
                    line.len().saturating_sub(1)
                };
                if cur.idx >= max {
                    return None;
                }
                let idx = cur.idx.saturating_add(count).min(max);
                MotionResult::chars(doc, TextPos { idx, ..cur }, MotionKind::Exclusive)
            }
            Motion::Up | Motion::Down => {
                let target = if m == Motion::Up {
                    if self.cursor.line <= bstart {
                        return None;
                    }
                    LineId(self.cursor.line.0.saturating_sub(count as u64)).max(bstart)
                } else {
                    let bottom = self.last_content_row(doc);
                    if self.cursor.line >= bottom {
                        return None;
                    }
                    LineId(self.cursor.line.0.saturating_add(count as u64)).min(bottom)
                };
                MotionResult::lines(self.col_on_row(doc, target)).keep_col(self.desired)
            }
            Motion::WordFwd(big) => {
                let mut p = cur;
                for i in 0..count {
                    let prev = p;
                    p = motion::word_fwd(doc, p, big);
                    if op_pending && i + 1 == count && p.first != prev.first {
                        // Last word of an operator stops at the end of the line.
                        let pl = doc.line(prev.first)?;
                        p = TextPos {
                            first: pl.first,
                            idx: pl.len(),
                        };
                    }
                    if p == prev {
                        break;
                    }
                }
                // Never land in the blank screen rows below the content.
                let bottom = self.last_content_row(doc);
                if doc.grid(p).line > bottom {
                    let bl = doc.line(bottom)?;
                    let idx = if op_pending {
                        bl.len()
                    } else {
                        bl.len().saturating_sub(1)
                    };
                    p = TextPos {
                        first: bl.first,
                        idx,
                    }
                    .max(cur);
                }
                if p == cur && !op_pending {
                    return None;
                }
                MotionResult::chars(doc, p, MotionKind::Exclusive)
            }
            Motion::WordBack(big) | Motion::WordEnd(big) | Motion::WordEndBack(big) => {
                let step = match m {
                    Motion::WordBack(_) => motion::word_back,
                    Motion::WordEnd(_) => motion::word_end,
                    _ => motion::word_end_back,
                };
                let bottom = self.last_content_row(doc);
                let mut p = cur;
                for _ in 0..count {
                    let mut n = step(doc, p, big);
                    if let Some(f) = floor
                        && n < f
                    {
                        n = f;
                    }
                    if n == p || doc.grid(n).line > bottom {
                        break;
                    }
                    p = n;
                }
                if p == cur {
                    return None;
                }
                let kind = if matches!(m, Motion::WordBack(_)) {
                    MotionKind::Exclusive
                } else {
                    MotionKind::Inclusive
                };
                MotionResult::chars(doc, p, kind)
            }
            Motion::LineStart => MotionResult::chars(
                doc,
                TextPos {
                    idx: min_idx,
                    ..cur
                },
                MotionKind::Exclusive,
            ),
            Motion::LineStartRaw => {
                MotionResult::chars(doc, TextPos { idx: 0, ..cur }, MotionKind::Exclusive)
            }
            Motion::FirstNonBlank => {
                let idx = match line.chars.get(min_idx..) {
                    Some(rest) if min_idx > 0 => rest
                        .iter()
                        .position(|c| !c.is_whitespace())
                        .map_or(min_idx, |i| min_idx + i),
                    _ => line.first_non_blank(),
                };
                MotionResult::chars(doc, TextPos { idx, ..cur }, MotionKind::Exclusive)
            }
            Motion::LineEnd | Motion::LastNonBlank => {
                let mut l = line.clone();
                for _ in 1..count {
                    match doc.next_line(&l) {
                        Some(n) => l = n,
                        None => break,
                    }
                }
                let idx = if m == Motion::LineEnd {
                    l.len().saturating_sub(1)
                } else {
                    l.last_non_blank()
                };
                let mut res = if l.is_empty() && l.first == line.first {
                    // `y$` on an empty line yanks nothing.
                    MotionResult::chars(
                        doc,
                        TextPos {
                            first: l.first,
                            idx,
                        },
                        MotionKind::Exclusive,
                    )
                } else if l.is_empty() {
                    // `y2$` ending on an empty line: up to and including the
                    // previous line's newline.
                    let pl = doc.prev_line(&l)?;
                    let mut r = MotionResult::chars(
                        doc,
                        TextPos {
                            first: pl.first,
                            idx: pl.len(),
                        },
                        MotionKind::Inclusive,
                    );
                    r.target = l.grid(0);
                    r
                } else {
                    MotionResult::chars(
                        doc,
                        TextPos {
                            first: l.first,
                            idx,
                        },
                        MotionKind::Inclusive,
                    )
                };
                res.desired = None;
                if m == Motion::LineEnd {
                    res.keep_col(Desired::Eol)
                } else {
                    res
                }
            }
            Motion::NextLineStart | Motion::PrevLineStart => {
                let bottom = self.last_content_row(doc);
                let mut l = line.clone();
                for _ in 0..count {
                    let n = if m == Motion::NextLineStart {
                        doc.next_line(&l)
                    } else {
                        doc.prev_line(&l)
                    };
                    match n {
                        Some(n) if n.first <= bottom || m == Motion::PrevLineStart => l = n,
                        _ => break,
                    }
                }
                if l.first == line.first {
                    return None;
                }
                MotionResult::lines(l.grid(l.first_non_blank()))
            }
            Motion::GotoFirst | Motion::GotoLast => {
                let row = if has_count {
                    LineId(bstart.0.saturating_add(count as u64 - 1)).min(bend)
                } else if m == Motion::GotoFirst {
                    bstart
                } else {
                    self.last_content_row(doc)
                };
                if m == Motion::GotoLast && !has_count && !op_pending {
                    self.viewport_top = None;
                    fx.push(Effect::SnapToBottom);
                }
                MotionResult::lines(self.first_non_blank_of(doc, row)).jump()
            }
            Motion::ScreenTop | Motion::ScreenMiddle | Motion::ScreenBottom => {
                let (top, _) = self.view(doc);
                let bottom = self
                    .view_bottom(doc)
                    .min(self.last_content_row(doc))
                    .max(top);
                let n = count as u64 - 1;
                let row = match m {
                    Motion::ScreenTop => LineId(top.0.saturating_add(n)).min(bottom),
                    Motion::ScreenBottom => LineId(bottom.0.saturating_sub(n)).max(top),
                    _ => LineId(top.0 + (bottom.0 - top.0) / 2),
                };
                let g = self.first_non_blank_of(doc, row);
                // Keep the target row itself (the logical line may start above).
                let g = if g.line == row {
                    g
                } else {
                    self.normalize(doc, GridPos::new(row, 0))
                };
                MotionResult::lines(g).jump()
            }
            Motion::Find(kind, ch) => {
                let idx = motion::find_char(&line, cur.idx, kind, ch, count, false)?;
                if idx < min_idx {
                    return None;
                }
                MotionResult::chars(doc, TextPos { idx, ..cur }, kind.kind())
            }
            Motion::RepeatFind(reverse) => {
                let (kind, ch) = self.last_find?;
                let kind = if reverse { kind.reversed() } else { kind };
                let idx = motion::find_char(&line, cur.idx, kind, ch, count, true)?;
                if idx < min_idx {
                    return None;
                }
                MotionResult::chars(doc, TextPos { idx, ..cur }, kind.kind())
            }
            Motion::HalfPageUp | Motion::HalfPageDown | Motion::PageUp | Motion::PageDown => {
                if op_pending {
                    return None;
                }
                let (_, rows) = self.view(doc);
                let amount = match m {
                    Motion::HalfPageUp | Motion::HalfPageDown => {
                        if has_count {
                            count
                        } else {
                            (rows / 2).max(1)
                        }
                    }
                    _ => rows.saturating_sub(2).max(1).saturating_mul(count),
                } as isize;
                let delta = if matches!(m, Motion::HalfPageUp | Motion::PageUp) {
                    -amount
                } else {
                    amount
                };
                let applied = self.scroll_view(doc, delta);
                if applied != 0 {
                    fx.push(Effect::ScrollLines(applied));
                }
                let bottom = self.last_content_row(doc);
                let row = self
                    .cursor
                    .line
                    .offset(delta)
                    .clamp(bstart, bend.min(bottom.max(self.cursor.line)));
                if row == self.cursor.line && applied == 0 {
                    return None;
                }
                // Keep the cursor inside the new viewport (and above the
                // blank screen rows below the content).
                let (top, _) = self.view(doc);
                let row = row.clamp(top, self.view_bottom(doc)).min(bottom.max(top));
                MotionResult::lines(self.col_on_row(doc, row)).keep_col(self.desired)
            }
            Motion::PromptPrev | Motion::PromptNext => {
                let zs = zones::sorted(doc.src);
                let rows: Vec<GridPos> = zs
                    .iter()
                    .filter_map(|z| zones::clamp_pos(doc.src, z.prompt_start))
                    .collect();
                self.zone_jump(&rows, m == Motion::PromptNext, count, doc)?
            }
            Motion::OutputPrev | Motion::OutputNext => {
                let zs = zones::sorted(doc.src);
                let rows: Vec<GridPos> = zs
                    .iter()
                    .filter_map(|z| z.output_start)
                    .filter(|l| *l >= bstart && *l <= bend)
                    .map(|l| GridPos::new(l, 0))
                    .collect();
                self.zone_jump(&rows, m == Motion::OutputNext, count, doc)?
            }
            Motion::ErrorPrev | Motion::ErrorNext => {
                let zs = zones::sorted(doc.src);
                let rows: Vec<GridPos> = zs
                    .iter()
                    .filter(|z| matches!(z.end, Some((_, code)) if code != 0))
                    .filter_map(|z| zones::clamp_pos(doc.src, z.prompt_start))
                    .collect();
                self.zone_jump(&rows, m == Motion::ErrorNext, count, doc)?
            }
            Motion::GotoInput => {
                let zs = zones::sorted(doc.src);
                let target = zs
                    .last()
                    .and_then(|z| z.input_start)
                    .and_then(|p| zones::clamp_pos(doc.src, p))
                    .unwrap_or_else(|| doc.src.live_cursor());
                let p = doc.pos_floor(self.normalize(doc, target))?;
                MotionResult::chars(doc, p, MotionKind::Exclusive).jump()
            }
            Motion::SearchNext(reverse) => {
                let (q, backward) = self.last_search.clone()?;
                fx.push(Effect::SearchNext { reverse });
                let p = self.search_from(doc, cur, &q, backward ^ reverse, count, fx)?;
                MotionResult::chars(doc, p, MotionKind::Exclusive).jump()
            }
            Motion::Mark(name, exact) => {
                let pos = if name == '\'' || name == '`' {
                    self.last_jump_from?
                } else {
                    self.marks.get(name)?
                };
                let pos = zones::clamp_pos(doc.src, pos)?;
                if exact {
                    let p = doc.pos_floor(self.normalize(doc, pos))?;
                    MotionResult::chars(doc, p, MotionKind::Exclusive).jump()
                } else {
                    MotionResult::lines(self.first_non_blank_of(doc, pos.line)).jump()
                }
            }
        };
        Some(r)
    }

    /// Jump to the `count`-th position before/after the cursor row.
    fn zone_jump(
        &self,
        rows: &[GridPos],
        forward: bool,
        count: usize,
        doc: &Doc,
    ) -> Option<MotionResult> {
        let line = self.cursor.line;
        let candidates: Vec<GridPos> = if forward {
            rows.iter().copied().filter(|p| p.line > line).collect()
        } else {
            rows.iter()
                .copied()
                .rev()
                .filter(|p| p.line < line)
                .collect()
        };
        if candidates.is_empty() {
            return None;
        }
        let target = candidates[(count - 1).min(candidates.len() - 1)];
        Some(MotionResult::lines(self.normalize(doc, target)).jump())
    }

    // ------------------------------------------------------------------
    // Search
    // ------------------------------------------------------------------

    fn start_search(&mut self, backward: bool) {
        self.search_input = Some(SearchInput {
            buf: String::new(),
            backward,
            prev_mode: self.mode,
            operator: self.pending.operator,
            register: self.pending.register,
            count: self.pending.count(),
        });
        self.mode = Mode::Search { backward };
    }

    fn search_from(
        &self,
        doc: &Doc,
        from: TextPos,
        query: &str,
        backward: bool,
        count: usize,
        fx: &mut Vec<Effect>,
    ) -> Option<TextPos> {
        let q = Query::new(query)?;
        let mut p = from;
        let mut wrapped = false;
        for _ in 0..count.min(10_000) {
            match search::find(doc, p, &q, backward, self.options.wrapscan) {
                Some(hit) => {
                    wrapped |= hit.wrapped;
                    p = hit.pos;
                }
                None => {
                    fx.push(Effect::StatusMessage(format!(
                        "E486: Pattern not found: {query}"
                    )));
                    return None;
                }
            }
        }
        if wrapped {
            fx.push(Effect::StatusMessage(
                if backward {
                    "search hit TOP, continuing at BOTTOM"
                } else {
                    "search hit BOTTOM, continuing at TOP"
                }
                .into(),
            ));
        }
        Some(p)
    }

    fn star_search(&mut self, backward: bool, doc: &Doc, fx: &mut Vec<Effect>) -> bool {
        let word = match textobj::select(doc, self.cursor, 'w', false, 1) {
            Some(ObjRange::Chars(a, b)) => doc.text(a, b, true),
            _ => String::new(),
        };
        if word.trim().is_empty() {
            fx.push(Effect::StatusMessage("E348: No string under cursor".into()));
            fx.push(Effect::Bell);
            return true;
        }
        self.last_search = Some((word.clone(), backward));
        fx.push(Effect::SearchUpdate {
            query: word,
            backward,
        });
        self.run_motion(Motion::SearchNext(false), doc, fx)
    }

    fn end_search(&mut self) -> Option<SearchInput> {
        let input = self.search_input.take()?;
        self.mode = if input.prev_mode.is_visual() && self.visual.is_some() {
            input.prev_mode
        } else {
            Mode::Normal
        };
        Some(input)
    }

    fn search_key(&mut self, key: VimKey, doc: &Doc, fx: &mut Vec<Effect>) {
        let Some(input) = &mut self.search_input else {
            self.mode = Mode::Normal;
            return;
        };
        let backward = input.backward;
        if key.is_escape() {
            self.end_search();
            let (query, backward) = self.last_search.clone().unwrap_or_default();
            fx.push(Effect::SearchUpdate { query, backward });
            return;
        }
        if key.is_plain(KeyCode::Enter) {
            let Some(input) = self.end_search() else {
                return;
            };
            let query = if input.buf.is_empty() {
                match &self.last_search {
                    Some((q, _)) => q.clone(),
                    None => {
                        fx.push(Effect::StatusMessage(
                            "E35: No previous regular expression".into(),
                        ));
                        fx.push(Effect::Bell);
                        return;
                    }
                }
            } else {
                input.buf.clone()
            };
            self.last_search = Some((query.clone(), backward));
            fx.push(Effect::SearchUpdate {
                query: query.clone(),
                backward,
            });
            let Some(cur) = doc.pos_floor(self.cursor) else {
                return;
            };
            let Some(p) = self.search_from(doc, cur, &query, backward, input.count, fx) else {
                fx.push(Effect::Bell);
                return;
            };
            let res = MotionResult::chars(doc, p, MotionKind::Exclusive).jump();
            match input.operator {
                Some(Operator::Yank) => {
                    let saved = std::mem::take(&mut self.pending);
                    self.pending.register = input.register;
                    self.yank_motion(res, doc, fx);
                    self.pending = saved;
                }
                None => self.move_to(res, doc),
            }
            return;
        }
        if key.is_plain(KeyCode::Backspace) || key.ctrl_char() == Some('h') {
            if input.buf.pop().is_none() {
                self.end_search();
                let (query, backward) = self.last_search.clone().unwrap_or_default();
                fx.push(Effect::SearchUpdate { query, backward });
                return;
            }
        } else if key.ctrl_char() == Some('u') {
            input.buf.clear();
        } else if let Some(c) = key.plain_char() {
            input.buf.push(c);
        } else {
            return;
        }
        fx.push(Effect::SearchUpdate {
            query: input.buf.clone(),
            backward,
        });
    }

    // ------------------------------------------------------------------
    // Command line
    // ------------------------------------------------------------------

    fn cmdline_key(&mut self, key: VimKey, doc: &Doc, fx: &mut Vec<Effect>) {
        let Some(input) = &mut self.cmd_input else {
            self.mode = Mode::Normal;
            return;
        };
        if key.is_escape() {
            self.mode = input.prev_mode;
            self.cmd_input = None;
            return;
        }
        if key.is_plain(KeyCode::Enter) {
            let (cmd, selection) = match input.buf.trim().strip_prefix(VISUAL_RANGE) {
                Some(cmd) => (cmd.trim_start().to_owned(), input.selection),
                None => (input.buf.trim().to_owned(), None),
            };
            self.mode = Mode::Normal;
            self.cmd_input = None;
            if !cmd.is_empty() {
                self.cmd_history.retain(|entry| entry != &cmd);
                self.cmd_history.push(cmd.clone());
                if self.cmd_history.len() > 200 {
                    self.cmd_history.remove(0);
                }
            }
            self.execute_command(&cmd, selection, doc, fx);
            return;
        }
        if key.is_plain(KeyCode::Tab) {
            input.complete(key.mods.contains(KeyMod::SHIFT));
            return;
        }
        let older = key.is_plain(KeyCode::Up) || key.ctrl_char() == Some('p');
        let newer = key.is_plain(KeyCode::Down) || key.ctrl_char() == Some('n');
        if !older
            && !newer
            && !key.is_plain(KeyCode::Backspace)
            && key.ctrl_char() != Some('u')
            && key.plain_char().is_none()
        {
            return;
        }
        input.index = None;
        input.completions.clear();
        if older || newer {
            let len = self.cmd_history.len();
            let current = input.history_index.unwrap_or(len);
            if current == len {
                input.draft.clone_from(&input.buf);
            }
            let next = if older {
                current.saturating_sub(1)
            } else {
                (current + 1).min(len)
            };
            input.history_index = (next < len).then_some(next);
            input
                .buf
                .clone_from(self.cmd_history.get(next).unwrap_or(&input.draft));
            return;
        }
        input.history_index = None;
        if key.is_plain(KeyCode::Backspace) {
            if input.buf.pop().is_none() {
                self.mode = input.prev_mode;
                self.cmd_input = None;
            }
        } else if key.ctrl_char() == Some('u') {
            input.buf.clear();
        } else if let Some(c) = key.plain_char() {
            input.buf.push(c);
        }
    }

    fn execute_command(
        &mut self,
        cmd: &str,
        selection: Option<Selection>,
        doc: &Doc,
        fx: &mut Vec<Effect>,
    ) {
        if let Some(cmd) = cmd.strip_prefix('!') {
            fx.push(Effect::ExCommand(ExCmd::ShellFilter {
                cmd: cmd.trim_start().into(),
                selection,
            }));
            return;
        }
        if cmd.is_empty() {
            return;
        }
        if let Ok(n) = cmd.parse::<u64>() {
            let Some((s, e)) = doc.bounds() else { return };
            let row = LineId(s.0.saturating_add(n.saturating_sub(1))).min(e);
            self.record_jump();
            self.cursor = self.first_non_blank_of(doc, row);
            self.desired = Desired::Col(self.cursor.col);
            return;
        }
        let mut words = cmd.split_whitespace();
        let action = match (words.next(), words.next(), words.next()) {
            (Some("tabnew" | "tabe"), None, None) => ExCmd::TabNew,
            (Some("tabn" | "tabnext"), None, None) => ExCmd::TabNext,
            (Some("tabp" | "tabprev"), None, None) => ExCmd::TabPrev,
            (Some("tabc" | "tabclose"), None, None) => ExCmd::TabClose,
            (Some(name @ ("w" | "write")), Some(_), _) => {
                ExCmd::WriteFile(cmd[name.len()..].trim_start().into())
            }
            (Some("set"), Some(arg), None) if !arg.starts_with('=') => {
                let (key, value) = arg
                    .split_once('=')
                    .map_or((arg, None), |(k, v)| (k, Some(v.to_owned())));
                ExCmd::SetOption {
                    key: key.into(),
                    value,
                }
            }
            (Some("save-session" | "mksession"), name, None) => {
                ExCmd::SaveSession(name.unwrap_or("default").into())
            }
            (Some("load-session" | "source-session"), name, None) => {
                ExCmd::LoadSession(name.unwrap_or("default").into())
            }
            (Some("sp" | "split"), None, None) => ExCmd::Split,
            (Some("vs" | "vsp" | "vsplit"), None, None) => ExCmd::Vsplit,
            (Some("q" | "quit" | "clo" | "close"), None, None) => ExCmd::Quit,
            (Some("theme"), Some(name), None) => ExCmd::SetTheme(name.into()),
            (Some("clear"), None, None) => ExCmd::Clear,
            (Some("noh" | "nohlsearch"), None, None) => {
                fx.push(Effect::SearchUpdate {
                    query: String::new(),
                    backward: false,
                });
                ExCmd::NoHlSearch
            }
            _ => {
                fx.push(Effect::StatusMessage(format!(
                    "E492: Not an editor command: {cmd}"
                )));
                return;
            }
        };
        fx.push(Effect::ExCommand(action));
    }
}

/// Single-character Normal/Visual motions.
fn normal_motion(c: char) -> Option<Motion> {
    Some(match c {
        'h' => Motion::Left,
        'l' | ' ' => Motion::Right,
        'j' => Motion::Down,
        'k' => Motion::Up,
        'w' => Motion::WordFwd(false),
        'W' => Motion::WordFwd(true),
        'b' => Motion::WordBack(false),
        'B' => Motion::WordBack(true),
        'e' => Motion::WordEnd(false),
        'E' => Motion::WordEnd(true),
        '0' => Motion::LineStart,
        '^' => Motion::FirstNonBlank,
        '$' => Motion::LineEnd,
        '+' => Motion::NextLineStart,
        '-' => Motion::PrevLineStart,
        'G' => Motion::GotoLast,
        'H' => Motion::ScreenTop,
        'M' => Motion::ScreenMiddle,
        'L' => Motion::ScreenBottom,
        ';' => Motion::RepeatFind(false),
        ',' => Motion::RepeatFind(true),
        'n' => Motion::SearchNext(false),
        'N' => Motion::SearchNext(true),
        _ => return None,
    })
}
