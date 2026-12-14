//! Per-pane GPUI view bridging `TerminalSession`, `VimEngine`, `TerminalElement`, IME,
//! Hybrid Prompt-Normal / Scrollback-Normal transitions, `<C-Space>` leader, Hint mode
//! (yank & open), Inline Vim Command Scratchpad (`RopeBuffer`), mouse selection/SGR, and StatusLine.

use std::collections::VecDeque;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, Bounds, ClipboardItem, Context, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, KeyDownEvent, KeyUpEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Render, ScrollDelta, ScrollEvent, UTF16Selection, Window, div,
    ease_out_quint, point, prelude::*, px, size,
};
use term::{
    Config, FocusDir, Palette, PaneId, PromptEditResponse, RenderSnapshot, RgbColor, SessionConfig,
    ShellViMode, SplitAxis, TabLayout, TermEvent, TermMode, TerminalSession, encode_key,
    encode_paste, encode_sgr_mouse,
};
use vim::{
    BufferAction, Effect, ExCmd, GridPos, HintMatch, HintOptions, HintRule, KeyCode, KeyMod,
    KeymapTrie, LineId, Mode, PaneCmd, RegisterContent, RopeBuffer, Selection, SelectionKind,
    TextSource, VimEngine, find_hints_with_options, find_matches,
};

use crate::key_map::{
    key_down_to_input_key, key_up_to_input_key, keystroke_to_vim_key,
    should_handle_in_key_down_terminal,
};
use crate::terminal_element::{RowShapeCache, TerminalElement};
use crate::theme::UiTheme;

#[derive(Clone, Debug)]
pub struct AppOptions {
    pub audit_keys: bool,
    pub win32_input_mode: bool,
    pub shell_program: Option<String>,
    pub theme_override: Option<String>,
    pub session_name: Option<String>,
}

/// Actions emitted by a pane up to `WorkspaceView`.
#[derive(Clone, Debug)]
pub enum PaneAction {
    FocusSelf(PaneId),
    TitleChanged { pane: PaneId, title: String },
    Split { pane: PaneId, axis: SplitAxis },
    FocusDir(FocusDir),
    Close(PaneId),
    ToggleZoom,
    Equalize,
    ResizeFocused(f32),
    SetTheme(String),
    FontSizeDelta(f32),
    FontSizeReset,
    SaveSession(String),
    LoadSession(String),
    TabNew,
    TabNext,
    TabPrev,
    TabClose,
    TabCloseIndex(usize),
    TabSelect(usize),
    ToggleTabLayout,
    SetTabLayout(TabLayout),
    ToggleSidebarCollapsed,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum HintAction {
    Yank,
    Open,
}

pub struct TerminalView {
    pane_id: PaneId,
    session: TerminalSession,
    vim: VimEngine,
    shell_vi_mode: ShellViMode,
    snapshot: RenderSnapshot,
    row_cache: RowShapeCache,
    focus_handle: FocusHandle,
    config: Config,
    options: AppOptions,
    is_pane_focused: bool,
    is_zoomed: bool,
    leader_pending: bool,
    active_hints: Vec<HintMatch>,
    hint_rules: Vec<HintRule>,
    hint_input: String,
    hint_action: HintAction,
    scratchpad: Option<RopeBuffer>,
    prompt_edit_req: Option<u64>,
    mouse_selection: Option<Selection>,
    mouse_dragging: bool,
    hovered_hyperlink: Option<(u32, String)>,
    visual_bell_active: bool,
    last_cols: usize,
    last_rows: usize,
    last_bounds: Bounds<Pixels>,
    last_cell_w: Pixels,
    last_cell_h: Pixels,
    title: String,
    status_message: Option<String>,
    frame_times_us: VecDeque<u64>,
    _bell_task: Option<gpui::Task<()>>,
    _timeout_task: Option<gpui::Task<()>>,
    _event_task: gpui::Task<()>,
}

impl EventEmitter<PaneAction> for TerminalView {}

impl TerminalView {
    pub fn new(
        pane_id: PaneId,
        config: Config,
        options: AppOptions,
        working_directory: Option<PathBuf>,
        initial_toast: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut cfg = SessionConfig::from_config(&config);
        if let Some(cwd) = working_directory {
            cfg.working_directory = Some(cwd);
        }
        if let Some(ref prog) = options.shell_program {
            cfg.shell_program = Some(prog.clone());
        }
        let theme_name = options.theme_override.as_deref().unwrap_or(&config.theme);
        if let Some(pal) = Palette::by_name(theme_name) {
            cfg.palette = pal;
        }

        let session = TerminalSession::spawn(cfg).expect("failed to spawn terminal PTY session");
        let events_rx = session.events();
        let focus_handle = cx.focus_handle();

        let event_task = cx.spawn(async move |this, cx| {
            while let Ok(ev) = events_rx.recv().await {
                let keep_going = this
                    .update(cx, |view, cx| match ev {
                        TermEvent::Wakeup => {
                            view.reconcile_vim();
                            cx.notify();
                            true
                        }
                        TermEvent::Title(t) => {
                            view.title = t.clone();
                            cx.emit(PaneAction::TitleChanged {
                                pane: view.pane_id,
                                title: short_title(&t),
                            });
                            cx.notify();
                            true
                        }
                        TermEvent::ResetTitle => {
                            view.title = "Viminal".to_string();
                            cx.emit(PaneAction::TitleChanged {
                                pane: view.pane_id,
                                title: "Viminal".to_string(),
                            });
                            cx.notify();
                            true
                        }
                        TermEvent::CwdChanged(_cwd) => {
                            if let Some(path) = view.session.current_cwd()
                                && let Some(name) = path.file_name().and_then(|n| n.to_str())
                            {
                                cx.emit(PaneAction::TitleChanged {
                                    pane: view.pane_id,
                                    title: name.to_string(),
                                });
                            }
                            true
                        }
                        TermEvent::ShellViMode(mode) => {
                            view.shell_vi_mode = mode;
                            cx.notify();
                            true
                        }
                        TermEvent::PromptReady => {
                            cx.notify();
                            true
                        }
                        TermEvent::PromptEditRequest(req) => {
                            if let Some(old_req) = view.prompt_edit_req.replace(req.req_id) {
                                view.session
                                    .respond_prompt_edit(old_req, PromptEditResponse::Cancel);
                            }
                            view.scratchpad = Some(RopeBuffer::with_cursor(&req.buffer, req.cursor));
                            view.status_message = Some(
                                "Live Prompt Bridge: Normal <CR>/C-Enter replaces · C-Shift-Enter executes · Esc cancels"
                                    .into(),
                            );
                            cx.notify();
                            true
                        }
                        TermEvent::ClipboardStore(text) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            true
                        }
                        TermEvent::Bell => {
                            view.trigger_visual_bell(cx);
                            cx.notify();
                            true
                        }
                        TermEvent::ChildExit(_status) => {
                            cx.emit(PaneAction::Close(view.pane_id));
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        });

        let mut snapshot = RenderSnapshot::new();
        session.take_snapshot(&mut snapshot);

        let mut vim = VimEngine::new();
        vim.options_mut().clipboard_unnamedplus = config.vim.clipboard_unnamedplus;
        apply_config_keymaps(&mut vim, &config);
        let hint_rules = config.hints.compile_rules();

        Self {
            pane_id,
            session,
            vim,
            shell_vi_mode: ShellViMode::Unknown,
            snapshot,
            row_cache: RowShapeCache::default(),
            focus_handle,
            config,
            options,
            is_pane_focused: true,
            is_zoomed: false,
            leader_pending: false,
            active_hints: Vec::new(),
            hint_rules,
            hint_input: String::new(),
            hint_action: HintAction::Yank,
            scratchpad: None,
            prompt_edit_req: None,
            mouse_selection: None,
            mouse_dragging: false,
            hovered_hyperlink: None,
            visual_bell_active: false,
            last_cols: 120,
            last_rows: 36,
            last_bounds: Bounds::default(),
            last_cell_w: px(8.4),
            last_cell_h: px(18.5),
            title: "Viminal".to_string(),
            status_message: initial_toast,
            frame_times_us: VecDeque::with_capacity(64),
            _bell_task: None,
            _timeout_task: None,
            _event_task: event_task,
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    pub fn current_cwd(&self) -> Option<PathBuf> {
        self.session.current_cwd()
    }

    pub fn sidebar_subtitle(&self) -> String {
        if let Some(path) = self.session.current_cwd() {
            let s = path.display().to_string();
            if let Some(home) = std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)
                && let Ok(rel) = path.strip_prefix(&home)
            {
                let rel_s = rel.display().to_string().replace('\\', "/");
                if rel_s.is_empty() {
                    return "~".into();
                }
                return format!("~/{rel_s}");
            }
            return s.replace('\\', "/");
        }
        if self.snapshot.tui_active() {
            "tui".into()
        } else {
            "shell".into()
        }
    }

    pub fn snapshot(&self) -> &RenderSnapshot {
        &self.snapshot
    }

    pub fn row_cache(&self) -> &RowShapeCache {
        &self.row_cache
    }

    pub fn row_cache_mut(&mut self) -> &mut RowShapeCache {
        &mut self.row_cache
    }

    pub fn font_settings(&self) -> (Option<String>, f32, f32) {
        (
            self.config.font.family.clone(),
            self.config.font.size,
            self.config.font.line_height,
        )
    }

    pub fn set_status_message(&mut self, msg: String, cx: &mut Context<Self>) {
        self.status_message = Some(msg);
        cx.notify();
    }

    pub fn apply_config(&mut self, cfg: Config, cx: &mut Context<Self>) {
        if let Some(pal) = Palette::by_name(&cfg.theme) {
            self.session.set_palette(pal);
        }
        self.session.set_min_contrast(cfg.ui.min_contrast);
        self.vim.options_mut().clipboard_unnamedplus = cfg.vim.clipboard_unnamedplus;
        apply_config_keymaps(&mut self.vim, &cfg);
        self.hint_rules = cfg.hints.compile_rules();
        self.config = cfg;
        self.row_cache.invalidate();
        self.status_message = Some("Reloaded viminal.toml".into());
        cx.notify();
    }

    pub fn set_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        self.config.font.size = size.clamp(8.0, 48.0);
        self.row_cache.invalidate();
        self.status_message = Some(format!("Font size: {:.1}px", self.config.font.size));
        cx.notify();
    }

    pub fn set_pane_focused(&mut self, focused: bool, cx: &mut Context<Self>) {
        if self.is_pane_focused != focused {
            self.is_pane_focused = focused;
            self.row_cache.invalidate();
            if self.session.term_mode().contains(TermMode::FOCUS_IN_OUT) {
                self.session.write_bytes(if focused {
                    b"\x1b[I".to_vec()
                } else {
                    b"\x1b[O".to_vec()
                });
            }
            cx.notify();
        }
    }

    pub fn set_zoomed(&mut self, zoomed: bool) {
        self.is_zoomed = zoomed;
    }

    pub fn is_pane_focused(&self) -> bool {
        self.is_pane_focused
    }

    pub fn apply_palette(&mut self, palette: Palette, name: &str, cx: &mut Context<Self>) {
        self.session.set_palette(palette);
        self.row_cache.invalidate();
        self.status_message = Some(format!("Theme: {name}"));
        cx.notify();
    }

    pub fn vim_mode(&self) -> Mode {
        self.vim.mode()
    }

    pub fn shell_vi_mode(&self) -> ShellViMode {
        self.shell_vi_mode
    }

    pub fn vim_cursor(&self) -> GridPos {
        self.vim.cursor()
    }

    pub fn vim_selection(&self) -> Option<Selection> {
        self.vim.selection().or(self.mouse_selection)
    }

    pub fn selection_bg(&self) -> RgbColor {
        self.session.palette().selection_bg
    }

    pub fn gutter_marks(&self) -> Vec<(LineId, i32)> {
        self.session.gutter_marks()
    }

    pub fn active_hints(&self) -> &[HintMatch] {
        &self.active_hints
    }

    pub fn hint_input(&self) -> &str {
        &self.hint_input
    }

    pub fn hovered_hyperlink_id(&self) -> Option<u32> {
        self.hovered_hyperlink.as_ref().map(|(id, _)| *id)
    }

    fn trigger_visual_bell(&mut self, cx: &mut Context<Self>) {
        if !self.config.ui.visual_bell {
            return;
        }
        self.visual_bell_active = true;
        let duration_ms = self.config.ui.bell_duration_ms.clamp(30, 1000);
        self._bell_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(duration_ms))
                .await;
            let _ = this.update(cx, |view, cx| {
                view.visual_bell_active = false;
                cx.notify();
            });
        }));
    }

    pub fn visible_search_matches(&self) -> Vec<(GridPos, GridPos)> {
        if self.vim.mode() == Mode::Terminal {
            return Vec::new();
        }
        let Some(query) = self.vim.search_query() else {
            return Vec::new();
        };
        if query.is_empty() || self.snapshot.rows == 0 {
            return Vec::new();
        }
        let top = self
            .snapshot
            .history_size
            .saturating_sub(self.snapshot.display_offset) as u64;
        let range = LineId(top)..=LineId(top + self.snapshot.rows.saturating_sub(1) as u64);
        self.session
            .with_text_source(|src| find_matches(src, query, range))
    }

    pub fn ensure_size(&mut self, cols: usize, rows: usize, cell_w: u16, cell_h: u16) {
        if cols != self.last_cols || rows != self.last_rows {
            self.last_cols = cols;
            self.last_rows = rows;
            self.row_cache.invalidate();
            self.session.resize(cols, rows, cell_w, cell_h);
        }
    }

    pub fn refresh_snapshot(&mut self, bounds: Bounds<Pixels>, cell_w: Pixels, cell_h: Pixels) {
        self.last_bounds = bounds;
        self.last_cell_w = cell_w;
        self.last_cell_h = cell_h;
        self.session.take_snapshot(&mut self.snapshot);
        let top = LineId(
            self.snapshot
                .history_size
                .saturating_sub(self.snapshot.display_offset) as u64,
        );
        self.vim.set_viewport(top, self.snapshot.rows);
    }

    pub fn record_frame_time_us(&mut self, us: u64) {
        if self.frame_times_us.len() >= 60 {
            self.frame_times_us.pop_front();
        }
        self.frame_times_us.push_back(us);
    }

    fn avg_frame_ms(&self) -> f64 {
        if self.frame_times_us.is_empty() {
            return 0.0;
        }
        let sum: u64 = self.frame_times_us.iter().sum();
        (sum as f64 / self.frame_times_us.len() as f64) / 1000.0
    }

    fn reconcile_vim(&mut self) {
        if self.vim.mode() != Mode::Terminal {
            let vim = &mut self.vim;
            self.session.with_text_source(|src| {
                vim.reconcile_eviction(src);
            });
        }
    }

    fn arm_prefix_timeout(&mut self, cx: &mut Context<Self>) {
        let timeout_ms = self.config.vim.timeout_ms.max(100);
        self._timeout_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(timeout_ms))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.leader_pending {
                    view.leader_pending = false;
                    cx.notify();
                }
                let fx = view.vim.flush_timeout();
                if !fx.is_empty() {
                    view.apply_effects(fx, None, cx);
                    cx.notify();
                }
            });
        }));
    }

    fn enter_hint_mode(&mut self, action: HintAction, cx: &mut Context<Self>) {
        let top = self
            .snapshot
            .history_size
            .saturating_sub(self.snapshot.display_offset) as u64;
        let range = LineId(top)..=LineId(top + self.snapshot.rows.saturating_sub(1) as u64);
        let hint_opts = HintOptions {
            alphabet: &self.config.hints.alphabet,
            custom_rules: &self.hint_rules,
        };
        let hints = self
            .session
            .with_text_source(|src| find_hints_with_options(src, range, &hint_opts));
        if hints.is_empty() {
            self.status_message = Some("No URLs, paths, or SHAs visible".into());
            cx.notify();
            return;
        }
        self.active_hints = hints;
        self.hint_input.clear();
        self.hint_action = action;
        let effects = self.vim.enter_hint();
        self.apply_effects(effects, None, cx);
        let verb = match action {
            HintAction::Yank => "yank",
            HintAction::Open => "open",
        };
        self.status_message = Some(format!("Hint: type label to {verb} (Esc cancels)"));
        cx.notify();
    }

    fn handle_hint_key(&mut self, vim_key: vim::VimKey, cx: &mut Context<Self>) -> bool {
        if self.vim.mode() != Mode::Hint {
            return false;
        }
        match vim_key.code {
            KeyCode::Escape => {
                self.active_hints.clear();
                self.hint_input.clear();
                let fx = self.vim.enter_terminal();
                self.apply_effects(fx, None, cx);
                cx.notify();
                true
            }
            KeyCode::Backspace => {
                self.hint_input.pop();
                cx.notify();
                true
            }
            KeyCode::Char(c)
                if !vim_key
                    .mods
                    .intersects(KeyMod::CTRL | KeyMod::ALT | KeyMod::SUPER) =>
            {
                self.hint_input.push(c.to_ascii_lowercase());
                if let Some(exact) = self
                    .active_hints
                    .iter()
                    .find(|h| h.label == self.hint_input)
                    .cloned()
                {
                    let action = self.hint_action;
                    self.active_hints.clear();
                    self.hint_input.clear();
                    let fx = self.vim.enter_terminal();
                    self.apply_effects(fx, None, cx);
                    match action {
                        HintAction::Yank => {
                            cx.write_to_clipboard(ClipboardItem::new_string(exact.text.clone()));
                            self.status_message = Some(format!("Yanked hint: {}", exact.text));
                        }
                        HintAction::Open => {
                            let target = resolve_open_target(&exact.text, self.current_cwd());
                            open_external_target(&target);
                            self.status_message = Some(format!("Opened: {}", exact.text));
                        }
                    }
                } else if !self
                    .active_hints
                    .iter()
                    .any(|h| h.label.starts_with(&self.hint_input))
                {
                    self.active_hints.clear();
                    self.hint_input.clear();
                    let fx = self.vim.enter_terminal();
                    self.apply_effects(fx, None, cx);
                    self.status_message = Some("No matching hint".into());
                }
                cx.notify();
                true
            }
            _ => true,
        }
    }

    fn handle_scratchpad_key(&mut self, vim_key: vim::VimKey, cx: &mut Context<Self>) -> bool {
        let Some(buf) = self.scratchpad.as_mut() else {
            return false;
        };
        let action = buf.handle_key(vim_key);
        let char_cursor = buf.char_cursor();
        match action {
            BufferAction::None | BufferAction::Bell => {}
            BufferAction::Cancel => {
                self.scratchpad = None;
                if let Some(req_id) = self.prompt_edit_req.take() {
                    self.session
                        .respond_prompt_edit(req_id, PromptEditResponse::Cancel);
                    self.status_message = Some("Prompt Bridge cancelled".into());
                } else {
                    self.status_message = Some("Scratchpad cancelled".into());
                }
            }
            BufferAction::Commit(text) => {
                self.scratchpad = None;
                if let Some(req_id) = self.prompt_edit_req.take() {
                    self.session.respond_prompt_edit(
                        req_id,
                        PromptEditResponse::Replace {
                            cursor: char_cursor,
                            buffer: text,
                        },
                    );
                    self.status_message = Some("Replaced live shell prompt".into());
                } else if !text.trim().is_empty() {
                    let mode = self.session.term_mode();
                    let bytes = encode_paste(&text, mode);
                    self.session.scroll_to_bottom();
                    if self.shell_vi_mode == ShellViMode::Normal && !self.snapshot.tui_active() {
                        // Enter shell insert before pasting composed command
                        self.session.write_bytes(b"i".to_vec());
                    }
                    self.session.write_bytes(bytes);
                    self.status_message = Some("Sent scratchpad to prompt".into());
                }
            }
            BufferAction::Execute(text) => {
                self.scratchpad = None;
                if let Some(req_id) = self.prompt_edit_req.take() {
                    self.session.respond_prompt_edit(
                        req_id,
                        PromptEditResponse::Execute {
                            cursor: char_cursor,
                            buffer: text,
                        },
                    );
                    self.status_message = Some("Executed command via Prompt Bridge".into());
                } else if !text.trim().is_empty() {
                    let mode = self.session.term_mode();
                    let mut bytes = encode_paste(&text, mode);
                    bytes.push(b'\r');
                    self.session.scroll_to_bottom();
                    if self.shell_vi_mode == ShellViMode::Normal && !self.snapshot.tui_active() {
                        self.session.write_bytes(b"i".to_vec());
                    }
                    self.session.write_bytes(bytes);
                    self.status_message = Some("Executed scratchpad command".into());
                }
            }
        }
        cx.notify();
        true
    }

    fn handle_leader_key(
        &mut self,
        vim_key: vim::VimKey,
        tui_active: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.vim.strict_passthrough() || tui_active {
            self.leader_pending = false;
            return false;
        }

        if !self.leader_pending && vim_key.code == KeyCode::Space && vim_key.mods == KeyMod::CTRL {
            self.leader_pending = true;
            self.arm_prefix_timeout(cx);
            cx.notify();
            return true;
        }

        if !self.leader_pending {
            return false;
        }

        self.leader_pending = false;
        match vim_key.code {
            KeyCode::Char('v') => cx.emit(PaneAction::Split {
                pane: self.pane_id,
                axis: SplitAxis::Vertical,
            }),
            KeyCode::Char('s') => cx.emit(PaneAction::Split {
                pane: self.pane_id,
                axis: SplitAxis::Horizontal,
            }),
            KeyCode::Char('h') => cx.emit(PaneAction::FocusDir(FocusDir::Left)),
            KeyCode::Char('j') => cx.emit(PaneAction::FocusDir(FocusDir::Down)),
            KeyCode::Char('k') => cx.emit(PaneAction::FocusDir(FocusDir::Up)),
            KeyCode::Char('l') => cx.emit(PaneAction::FocusDir(FocusDir::Right)),
            KeyCode::Char('x') | KeyCode::Char('c') | KeyCode::Char('q') => {
                cx.emit(PaneAction::Close(self.pane_id))
            }
            KeyCode::Char('z') => cx.emit(PaneAction::ToggleZoom),
            KeyCode::Char('=') => cx.emit(PaneAction::Equalize),
            KeyCode::Char('>') => cx.emit(PaneAction::ResizeFocused(0.08)),
            KeyCode::Char('<') => cx.emit(PaneAction::ResizeFocused(-0.08)),
            KeyCode::Char('t') => cx.emit(PaneAction::TabNew),
            KeyCode::Char('n') => cx.emit(PaneAction::TabNext),
            KeyCode::Char('p') => cx.emit(PaneAction::TabPrev),
            KeyCode::Char('W') => cx.emit(PaneAction::TabClose),
            KeyCode::Char('b') => cx.emit(PaneAction::ToggleTabLayout),
            KeyCode::Char('B') => cx.emit(PaneAction::ToggleSidebarCollapsed),
            KeyCode::Char('f') => self.enter_hint_mode(HintAction::Yank, cx),
            KeyCode::Char('F') => self.enter_hint_mode(HintAction::Open, cx),
            KeyCode::Char('e') => {
                if self
                    .session
                    .trigger_prompt_edit(self.options.win32_input_mode)
                {
                    self.status_message = Some("Requesting live shell prompt buffer...".into());
                } else {
                    self.prompt_edit_req = None;
                    self.scratchpad = Some(RopeBuffer::new(""));
                    self.status_message = Some(
                        "Vim scratchpad (bridge inactive): C-Enter / Normal <CR> pastes · C-Shift-Enter runs"
                            .into(),
                    );
                }
            }
            KeyCode::Char('E') => self.open_scrollback_in_editor(cx),
            KeyCode::Char('[') => {
                let vim = &mut self.vim;
                let fx = self.session.with_text_source(|src| vim.enter_normal(src));
                self.apply_effects(fx, None, cx);
            }
            KeyCode::Space if vim_key.mods == KeyMod::CTRL => {
                self.session.write_bytes(vec![0x00]);
            }
            KeyCode::Escape => {}
            _ => {
                self.status_message = Some("Unknown <C-Space> leader key".into());
            }
        }
        cx.notify();
        true
    }

    fn handle_platform_shortcut(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let ks = &ev.keystroke;
        #[cfg(target_os = "macos")]
        let (is_copy, is_paste, is_new_tab, is_close) = (
            ks.modifiers.platform && !ks.modifiers.shift && ks.key == "c",
            ks.modifiers.platform && !ks.modifiers.shift && ks.key == "v",
            ks.modifiers.platform && !ks.modifiers.shift && ks.key == "t",
            ks.modifiers.platform && !ks.modifiers.shift && ks.key == "w",
        );
        #[cfg(not(target_os = "macos"))]
        let (is_copy, is_paste, is_new_tab, is_close) = (
            ks.modifiers.control && ks.modifiers.shift && ks.key.eq_ignore_ascii_case("c"),
            ks.modifiers.control && ks.modifiers.shift && ks.key.eq_ignore_ascii_case("v"),
            ks.modifiers.control && ks.modifiers.shift && ks.key.eq_ignore_ascii_case("t"),
            ks.modifiers.control && ks.modifiers.shift && ks.key.eq_ignore_ascii_case("w"),
        );

        // Font zoom: Ctrl+= / Ctrl+- / Ctrl+0 (Cmd on macOS)
        #[cfg(target_os = "macos")]
        let zoom_mod = ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt;
        #[cfg(not(target_os = "macos"))]
        let zoom_mod = ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform;

        if zoom_mod {
            if ks.key == "=" || ks.key == "+" || ks.key_char.as_deref() == Some("+") {
                cx.emit(PaneAction::FontSizeDelta(1.0));
                return true;
            }
            if ks.key == "-" || ks.key_char.as_deref() == Some("-") {
                cx.emit(PaneAction::FontSizeDelta(-1.0));
                return true;
            }
            if ks.key == "0" && !ks.modifiers.shift {
                cx.emit(PaneAction::FontSizeReset);
                return true;
            }
        }

        // Alt+1..9 quick tab jump (outside TUI passthrough)
        if ks.modifiers.alt
            && !ks.modifiers.control
            && !ks.modifiers.platform
            && !self.snapshot.tui_active()
            && ks.key.len() == 1
            && let Some(d) = ks.key.chars().next().and_then(|c| c.to_digit(10))
            && (1..=9).contains(&d)
        {
            cx.emit(PaneAction::TabSelect((d - 1) as usize));
            return true;
        }

        if is_new_tab {
            cx.emit(PaneAction::TabNew);
            return true;
        }

        if is_close {
            cx.emit(PaneAction::Close(self.pane_id));
            return true;
        }

        if is_copy {
            if let Some(sel) = self.vim_selection() {
                let vim = &self.vim;
                let text = self
                    .session
                    .with_text_source(|src| vim.extract_selection_text(src, &sel));
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.mouse_selection = None;
                self.status_message = Some("Yanked selection".into());
                cx.notify();
            }
            return true;
        }

        if is_paste {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                let mode = self.session.term_mode();
                let bytes = encode_paste(&text, mode);
                self.session.write_bytes(bytes);
                if self.vim.mode() != Mode::Terminal {
                    let effects = self.vim.enter_terminal();
                    self.apply_effects(effects, None, cx);
                }
            }
            return true;
        }
        false
    }

    fn try_hybrid_prompt_normal_transition(
        &mut self,
        vim_key: vim::VimKey,
        tui_active: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.vim.mode() != Mode::Terminal
            || self.vim.strict_passthrough()
            || tui_active
            || self.shell_vi_mode != ShellViMode::Normal
        {
            return false;
        }

        let no_ctrl_alt = !vim_key
            .mods
            .intersects(KeyMod::CTRL | KeyMod::ALT | KeyMod::SUPER);

        if no_ctrl_alt && vim_key.code == KeyCode::Char('j') {
            return true;
        }

        if no_ctrl_alt && vim_key.code == KeyCode::Char('k') {
            let can_go_up = self.session.with_text_source(|src| {
                src.line_bounds()
                    .is_some_and(|bounds| src.live_cursor().line > *bounds.start())
            });
            if !can_go_up {
                return true;
            }
            let vim = &mut self.vim;
            let effects = self
                .session
                .with_text_source(|src| vim.enter_normal_above_prompt(src));
            self.apply_effects(effects, None, cx);
            cx.notify();
            return true;
        }

        let enters_scrollback_and_runs = (vim_key.mods.contains(KeyMod::CTRL)
            && !vim_key.mods.intersects(KeyMod::ALT | KeyMod::SUPER)
            && matches!(
                vim_key.code,
                KeyCode::Char('u') | KeyCode::Char('b') | KeyCode::Char('v')
            ))
            || (no_ctrl_alt
                && matches!(
                    vim_key.code,
                    KeyCode::Char('/')
                        | KeyCode::Char('?')
                        | KeyCode::Char(':')
                        | KeyCode::Char('v')
                        | KeyCode::Char('V')
                ));

        if enters_scrollback_and_runs {
            let vim = &mut self.vim;
            let mut effects = self.session.with_text_source(|src| vim.enter_normal(src));
            let more = self
                .session
                .with_text_source(|src| vim.handle_key(vim_key, src, false));
            effects.extend(more);
            self.apply_effects(effects, None, cx);
            cx.notify();
            return true;
        }

        false
    }

    fn point_to_grid_pos(&self, pos: Point<Pixels>) -> Option<(usize, usize, GridPos)> {
        let rel_x = f32::from(pos.x - self.last_bounds.origin.x) - 4.0;
        let rel_y = f32::from(pos.y - self.last_bounds.origin.y);
        if rel_x < 0.0 || rel_y < 0.0 {
            return None;
        }
        let col = (rel_x / f32::from(self.last_cell_w).max(1.0)).floor() as usize;
        let row = (rel_y / f32::from(self.last_cell_h).max(1.0)).floor() as usize;
        if row >= self.snapshot.rows || col >= self.snapshot.cols {
            return None;
        }
        let top = self
            .snapshot
            .history_size
            .saturating_sub(self.snapshot.display_offset) as u64;
        Some((row, col, GridPos::new(LineId(top + row as u64), col)))
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        cx.emit(PaneAction::FocusSelf(self.pane_id));

        let Some((vp_row, col, grid_pos)) = self.point_to_grid_pos(ev.position) else {
            return;
        };

        let mode = self.session.term_mode();
        let app_mouse = mode.intersects(TermMode::MOUSE_MODE) && !ev.modifiers.shift;
        if app_mouse && self.vim.mode() == Mode::Terminal {
            let btn = match ev.button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                _ => return,
            };
            self.session
                .write_bytes(encode_sgr_mouse(btn, col + 1, vp_row + 1, true));
            return;
        }

        if ev.button != MouseButton::Left {
            return;
        }

        // Ctrl+Click (Cmd+Click on macOS) opens OSC 8 hyperlinks or visible URLs/paths under cursor
        #[cfg(target_os = "macos")]
        let open_mod = ev.modifiers.platform && !ev.modifiers.control && !ev.modifiers.alt;
        #[cfg(not(target_os = "macos"))]
        let open_mod = ev.modifiers.control && !ev.modifiers.alt && !ev.modifiers.platform;
        if open_mod {
            if let Some(uri) = self.snapshot.hyperlink_at(vp_row, col).map(str::to_string) {
                let target = resolve_open_target(&uri, self.current_cwd());
                open_external_target(&target);
                self.status_message = Some(format!("Opened link: {uri}"));
                cx.notify();
                return;
            }
            let hint_opts = HintOptions {
                alphabet: &self.config.hints.alphabet,
                custom_rules: &self.hint_rules,
            };
            let hit = self.session.with_text_source(|src| {
                find_hints_with_options(src, grid_pos.line..=grid_pos.line, &hint_opts)
                    .into_iter()
                    .find(|h| grid_pos >= h.start && grid_pos <= h.end)
            });
            if let Some(hit) = hit {
                let target = resolve_open_target(&hit.text, self.current_cwd());
                open_external_target(&target);
                self.status_message = Some(format!("Opened: {}", hit.text));
                cx.notify();
                return;
            }
        }

        if self.vim.mode() != Mode::Terminal {
            let vim = &mut self.vim;
            self.session.with_text_source(|src| {
                vim.set_cursor(src, grid_pos);
            });
            self.mouse_selection = None;
            cx.notify();
            return;
        }

        if ev.click_count >= 3 {
            self.mouse_selection = Some(Selection {
                kind: SelectionKind::Line,
                anchor: grid_pos,
                cursor: grid_pos,
                block_to_eol: false,
            });
            self.mouse_dragging = false;
        } else if ev.click_count == 2 {
            let (start_col, end_col) = self.word_bounds_at(vp_row, col);
            self.mouse_selection = Some(Selection {
                kind: SelectionKind::Char,
                anchor: GridPos::new(grid_pos.line, start_col),
                cursor: GridPos::new(grid_pos.line, end_col),
                block_to_eol: false,
            });
            self.mouse_dragging = false;
        } else {
            self.mouse_selection = Some(Selection {
                kind: SelectionKind::Char,
                anchor: grid_pos,
                cursor: grid_pos,
                block_to_eol: false,
            });
            self.mouse_dragging = true;
        }
        cx.notify();
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.mouse_dragging {
            if let Some((_, _, grid_pos)) = self.point_to_grid_pos(ev.position)
                && let Some(sel) = &mut self.mouse_selection
            {
                sel.cursor = grid_pos;
                cx.notify();
            }
            return;
        }

        #[cfg(target_os = "macos")]
        let open_mod = ev.modifiers.platform && !ev.modifiers.control && !ev.modifiers.alt;
        #[cfg(not(target_os = "macos"))]
        let open_mod = ev.modifiers.control && !ev.modifiers.alt && !ev.modifiers.platform;

        let next_hover = if open_mod
            && let Some((vp_row, col, _)) = self.point_to_grid_pos(ev.position)
            && let Some(id) = self.snapshot.row_cells(vp_row)[col].hyperlink
            && let Some(uri) = self.snapshot.hyperlink_at(vp_row, col)
        {
            Some((id, uri.to_string()))
        } else {
            None
        };

        if self.hovered_hyperlink != next_hover {
            let had_hover = self.hovered_hyperlink.is_some();
            if let Some((_, ref uri)) = next_hover {
                #[cfg(target_os = "macos")]
                let label = "Cmd+Click";
                #[cfg(not(target_os = "macos"))]
                let label = "Ctrl+Click";
                self.status_message = Some(format!("{label}: {uri}"));
            } else if had_hover {
                self.status_message = None;
            }
            self.hovered_hyperlink = next_hover;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, ev: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let mode = self.session.term_mode();
        let app_mouse = mode.intersects(TermMode::MOUSE_MODE) && !ev.modifiers.shift;
        if app_mouse && self.vim.mode() == Mode::Terminal {
            if let Some((vp_row, col, _)) = self.point_to_grid_pos(ev.position) {
                let btn = match ev.button {
                    MouseButton::Left => 0,
                    MouseButton::Middle => 1,
                    MouseButton::Right => 2,
                    _ => return,
                };
                self.session
                    .write_bytes(encode_sgr_mouse(btn, col + 1, vp_row + 1, false));
            }
            return;
        }

        if self.mouse_dragging {
            self.mouse_dragging = false;
            if let Some(sel) = self.mouse_selection
                && sel.anchor == sel.cursor
                && sel.kind == SelectionKind::Char
            {
                self.mouse_selection = None;
                cx.notify();
            }
        }
    }

    fn word_bounds_at(&self, vp_row: usize, col: usize) -> (usize, usize) {
        let row = self.snapshot.row_cells(vp_row);
        if col >= row.len() {
            return (col, col);
        }
        let is_word =
            |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | '\\');
        let target_word = is_word(row[col].ch);
        let mut s = col;
        while s > 0 && is_word(row[s - 1].ch) == target_word {
            s -= 1;
        }
        let mut e = col;
        while e + 1 < row.len() && is_word(row[e + 1].ch) == target_word {
            e += 1;
        }
        (s, e)
    }

    fn open_scrollback_in_editor(&mut self, cx: &mut Context<Self>) {
        let vim = &self.vim;
        let text = self
            .session
            .with_text_source(|src| vim.extract_all_text(src));
        let tmp =
            std::env::temp_dir().join(format!("viminal-scrollback-{}.txt", std::process::id()));
        if let Err(err) = std::fs::write(&tmp, &text) {
            self.status_message = Some(format!("Failed to export scrollback: {err}"));
            cx.notify();
            return;
        }
        let editor = std::env::var("VISUAL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("EDITOR")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
        if let Some(ed) = editor {
            let _ = std::process::Command::new(&ed).arg(&tmp).spawn();
            self.status_message = Some(format!("Opened scrollback in {ed}"));
        } else {
            open_external_target(&tmp.display().to_string());
            self.status_message = Some(format!("Opened {}", tmp.display()));
        }
        cx.notify();
    }

    fn run_shell_filter(
        &mut self,
        cmd: String,
        selection: Option<Selection>,
        cx: &mut Context<Self>,
    ) {
        let trimmed = cmd.trim().to_string();
        if trimmed.is_empty() {
            self.status_message = Some("Usage: :!<cmd> or :'<,'>!<cmd>".into());
            cx.notify();
            return;
        }
        let sel = selection.unwrap_or(Selection {
            kind: SelectionKind::Line,
            anchor: self.vim.cursor(),
            cursor: self.vim.cursor(),
            block_to_eol: false,
        });
        let vim = &self.vim;
        let stdin_text = self
            .session
            .with_text_source(|src| vim.extract_selection_text(src, &sel));
        let cwd = self.current_cwd();
        self.status_message = Some(format!("Running !{trimmed}..."));
        cx.notify();

        let cmd_for_task = trimmed.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    use std::io::Write;
                    use std::process::{Command, Stdio};

                    #[cfg(windows)]
                    let mut proc = {
                        let mut c = Command::new("pwsh");
                        c.args(["-NoLogo", "-NoProfile", "-Command", &cmd_for_task]);
                        c
                    };
                    #[cfg(not(windows))]
                    let mut proc = {
                        let mut c = Command::new("sh");
                        c.args(["-c", &cmd_for_task]);
                        c
                    };
                    if let Some(dir) = cwd {
                        proc.current_dir(dir);
                    }
                    proc.stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());

                    let mut child = match proc.spawn() {
                        Ok(c) => c,
                        Err(err) => return Err(format!("spawn failed: {err}")),
                    };
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(stdin_text.as_bytes());
                    }
                    match child.wait_with_output() {
                        Ok(out) => {
                            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
                            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
                            if out.status.success() {
                                Ok(stdout)
                            } else {
                                let msg = stderr.lines().next().unwrap_or("command failed").trim();
                                Err(format!("exit {}: {msg}", out.status.code().unwrap_or(-1)))
                            }
                        }
                        Err(err) => Err(format!("wait failed: {err}")),
                    }
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(stdout) => {
                        let linewise = stdout.ends_with('\n');
                        let lines = stdout.lines().count();
                        view.vim.set_register(
                            '"',
                            RegisterContent {
                                text: stdout.clone(),
                                linewise,
                            },
                        );
                        cx.write_to_clipboard(ClipboardItem::new_string(stdout));
                        view.status_message = Some(format!(
                            "!{trimmed} -> copied {lines} line(s) to clipboard & \" (gp to paste)"
                        ));
                    }
                    Err(err) => {
                        view.status_message = Some(format!("!{trimmed}: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_set_option(&mut self, key: &str, value: Option<&str>, cx: &mut Context<Self>) {
        match key.to_ascii_lowercase().as_str() {
            "wrapscan" | "ws" => {
                self.vim.options_mut().wrapscan = true;
                self.status_message = Some("wrapscan = on".into());
            }
            "nowrapscan" | "nows" => {
                self.vim.options_mut().wrapscan = false;
                self.status_message = Some("wrapscan = off".into());
            }
            "visualbell" | "vb" => {
                self.config.ui.visual_bell = true;
                self.status_message = Some("visualbell = on".into());
            }
            "novisualbell" | "novb" => {
                self.config.ui.visual_bell = false;
                self.status_message = Some("visualbell = off".into());
            }
            "sidebar" => {
                cx.emit(PaneAction::SetTabLayout(TabLayout::Sidebar));
                self.status_message = Some("tab_layout = sidebar".into());
            }
            "topbar" => {
                cx.emit(PaneAction::SetTabLayout(TabLayout::Topbar));
                self.status_message = Some("tab_layout = topbar".into());
            }
            "tablayout" | "tabs" => match value.map(|v| v.to_ascii_lowercase()).as_deref() {
                Some("sidebar") => {
                    cx.emit(PaneAction::SetTabLayout(TabLayout::Sidebar));
                    self.status_message = Some("tab_layout = sidebar".into());
                }
                Some("topbar") => {
                    cx.emit(PaneAction::SetTabLayout(TabLayout::Topbar));
                    self.status_message = Some("tab_layout = topbar".into());
                }
                _ => {
                    self.status_message = Some("Usage: :set tablayout=sidebar|topbar".into());
                }
            },
            "mincontrast" | "contrast" => {
                if let Some(raw) = value
                    && let Ok(ratio) = raw.parse::<f32>()
                    && ratio.is_finite()
                    && (1.0..=21.0).contains(&ratio)
                {
                    self.config.ui.min_contrast = ratio;
                    self.session.set_min_contrast(ratio);
                    self.row_cache.invalidate();
                    self.status_message = Some(format!("min_contrast = {ratio:.1}"));
                } else {
                    self.status_message =
                        Some("Usage: :set mincontrast=4.5 (range 1.0..=21.0)".into());
                }
            }
            "unnamedplus" => {
                self.vim.options_mut().clipboard_unnamedplus = true;
                self.status_message = Some("clipboard = unnamedplus".into());
            }
            "nounnamedplus" => {
                self.vim.options_mut().clipboard_unnamedplus = false;
                self.status_message = Some("clipboard = internal".into());
            }
            "fontsize" | "font_size" => {
                if let Some(v) = value.and_then(|s| s.parse::<f32>().ok()) {
                    self.set_font_size(v, cx);
                    return;
                }
                self.status_message = Some(format!("fontsize = {:.1}", self.config.font.size));
            }
            "lineheight" | "line_height" => {
                if let Some(v) = value.and_then(|s| s.parse::<f32>().ok()) {
                    self.config.font.line_height = v.clamp(1.0, 2.2);
                    self.row_cache.invalidate();
                    self.status_message =
                        Some(format!("lineheight = {:.2}", self.config.font.line_height));
                } else {
                    self.status_message =
                        Some(format!("lineheight = {:.2}", self.config.font.line_height));
                }
            }
            "theme" => {
                if let Some(v) = value {
                    cx.emit(PaneAction::SetTheme(v.to_string()));
                } else {
                    self.status_message = Some(format!("theme = {}", self.config.theme));
                }
            }
            other => {
                self.status_message = Some(format!("Unknown option: {other}"));
            }
        }
        cx.notify();
    }

    fn write_scrollback_to_file(&mut self, raw_path: &str, cx: &mut Context<Self>) {
        let path = {
            let p = PathBuf::from(raw_path.trim());
            if p.is_absolute() {
                p
            } else if let Some(cwd) = self.current_cwd() {
                cwd.join(p)
            } else {
                p
            }
        };
        let vim = &self.vim;
        let sel = self.vim_selection();
        let text = self.session.with_text_source(|src| match sel {
            Some(ref s) => vim.extract_selection_text(src, s),
            None => vim.extract_all_text(src),
        });
        let lines = text.lines().count();
        match std::fs::write(&path, &text) {
            Ok(()) => {
                self.status_message = Some(format!("Wrote {lines} lines to {}", path.display()));
            }
            Err(err) => {
                self.status_message = Some(format!("Write failed: {err}"));
            }
        }
        cx.notify();
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if ev.keystroke.is_ime_in_progress() {
            return;
        }

        if self.options.audit_keys {
            let mode = self.session.term_mode();
            let encoded = key_down_to_input_key(ev)
                .map(|ik| encode_key(&ik, mode, self.options.win32_input_mode));
            tracing::info!(
                key = %ev.keystroke.key,
                key_char = ?ev.keystroke.key_char,
                ctrl = ev.keystroke.modifiers.control,
                alt = ev.keystroke.modifiers.alt,
                shift = ev.keystroke.modifiers.shift,
                cmd = ev.keystroke.modifiers.platform,
                is_held = ev.is_held,
                shell_mode = ?self.shell_vi_mode,
                vim_mode = ?self.vim.mode(),
                encoded_hex = ?encoded.as_ref().map(|b| b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")),
                "KEY_DOWN audit"
            );
        }

        if self.handle_platform_shortcut(ev, cx) {
            cx.stop_propagation();
            return;
        }

        self.mouse_selection = None;

        if self.vim.mode() != Mode::Terminal
            && let Some(clip) = cx.read_from_clipboard().and_then(|item| item.text())
        {
            self.vim.set_register(
                '+',
                RegisterContent {
                    text: clip,
                    linewise: false,
                },
            );
        }

        let tui_active = self.snapshot.tui_active();

        if let Some(vim_key) = keystroke_to_vim_key(&ev.keystroke) {
            if self.handle_scratchpad_key(vim_key, cx) {
                cx.stop_propagation();
                return;
            }

            if self.handle_hint_key(vim_key, cx) {
                cx.stop_propagation();
                return;
            }

            if self.handle_leader_key(vim_key, tui_active, cx) {
                cx.stop_propagation();
                return;
            }

            if self.try_hybrid_prompt_normal_transition(vim_key, tui_active, cx) {
                cx.stop_propagation();
                return;
            }

            if self.vim.mode() == Mode::Normal
                && !vim_key
                    .mods
                    .intersects(KeyMod::CTRL | KeyMod::ALT | KeyMod::SUPER)
                && vim_key.code == KeyCode::Char('j')
                && !tui_active
                && self.shell_vi_mode == ShellViMode::Normal
            {
                let cur_line = self.vim.cursor().line;
                let live_line = self.session.with_text_source(|src| src.live_cursor().line);
                if cur_line >= live_line {
                    let effects = self.vim.enter_terminal();
                    self.apply_effects(effects, None, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
            }

            let was_scrollback_normal = self.vim.mode() == Mode::Normal;
            let insert_trigger_char = if was_scrollback_normal
                && !vim_key
                    .mods
                    .intersects(KeyMod::CTRL | KeyMod::ALT | KeyMod::SUPER)
            {
                match vim_key.code {
                    KeyCode::Char(c @ ('i' | 'a' | 'I' | 'A')) => Some(c),
                    _ => None,
                }
            } else {
                None
            };

            let vim = &mut self.vim;
            let effects = self
                .session
                .with_text_source(|src| vim.handle_key(vim_key, src, tui_active));

            if (effects.is_empty()
                && vim_key.mods == KeyMod::CTRL
                && vim_key.code == KeyCode::Char('\\'))
                || self.vim.has_pending_keymap()
            {
                self.arm_prefix_timeout(cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }

            let only_passthrough =
                effects.len() == 1 && matches!(effects[0], Effect::PassThrough(_));
            if !only_passthrough {
                self.apply_effects(effects, Some(ev), cx);
                if let Some(ch) = insert_trigger_char
                    && self.vim.mode() == Mode::Terminal
                    && self.shell_vi_mode == ShellViMode::Normal
                    && !tui_active
                {
                    self.session.write_bytes(vec![ch as u8]);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }

        if self.vim.mode() == Mode::Terminal
            && should_handle_in_key_down_terminal(&ev.keystroke)
            && let Some(input_key) = key_down_to_input_key(ev)
        {
            let mode = self.session.term_mode();
            let bytes = encode_key(&input_key, mode, self.options.win32_input_mode);
            if !bytes.is_empty() {
                self.session.scroll_to_bottom();
                self.session.write_bytes(bytes);
            }
            cx.stop_propagation();
        }
    }

    fn on_key_up(&mut self, ev: &KeyUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        if self.vim.mode() != Mode::Terminal || self.scratchpad.is_some() {
            return;
        }
        let mode = self.session.term_mode();
        let needs_key_up =
            mode.contains(TermMode::REPORT_EVENT_TYPES) || self.options.win32_input_mode;
        if !needs_key_up {
            return;
        }
        if let Some(input_key) = key_up_to_input_key(ev) {
            let bytes = encode_key(&input_key, mode, self.options.win32_input_mode);
            if !bytes.is_empty() {
                self.session.write_bytes(bytes);
            }
        }
    }

    fn on_scroll_wheel(&mut self, ev: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let lines = match ev.delta {
            ScrollDelta::Lines(delta) => (delta.y * 3.0).round() as isize,
            ScrollDelta::Pixels(delta) => {
                let lh = f32::from(self.last_cell_h).max(1.0);
                (f32::from(delta.y) / lh).round() as isize
            }
        };
        if lines == 0 {
            return;
        }
        let mode = self.session.term_mode();
        if mode.intersects(TermMode::MOUSE_MODE) && self.vim.mode() == Mode::Terminal {
            if let Some((vp_row, col, _)) = self.point_to_grid_pos(ev.position) {
                let btn = if lines > 0 { 64 } else { 65 };
                self.session
                    .write_bytes(encode_sgr_mouse(btn, col + 1, vp_row + 1, true));
            }
            return;
        }
        self.session.scroll_display(lines);
        cx.notify();
    }

    fn apply_effects(
        &mut self,
        effects: Vec<Effect>,
        origin_ev: Option<&KeyDownEvent>,
        cx: &mut Context<Self>,
    ) {
        for effect in effects {
            match effect {
                Effect::PassThrough(key) => {
                    if let Some(ev) = origin_ev
                        && let Some(input_key) = key_down_to_input_key(ev)
                    {
                        let mode = self.session.term_mode();
                        let bytes = encode_key(&input_key, mode, self.options.win32_input_mode);
                        if !bytes.is_empty() {
                            self.session.scroll_to_bottom();
                            self.session.write_bytes(bytes);
                        }
                    } else if key.mods == KeyMod::CTRL && key.code == KeyCode::Char('\\') {
                        self.session.write_bytes(vec![0x1c]);
                    }
                }
                Effect::EnterMode(mode) => {
                    if mode == Mode::Terminal {
                        self.status_message = None;
                        self.active_hints.clear();
                        self.hint_input.clear();
                    }
                }
                Effect::MoveCursor(pos) => {
                    self.session.scroll_to_line_id(pos.line);
                }
                Effect::ScrollLines(delta) => {
                    self.session.scroll_display(-delta);
                }
                Effect::ScrollToLine(line) => {
                    self.session.scroll_top_to_line_id(line);
                }
                Effect::SnapToBottom => {
                    self.session.scroll_to_bottom();
                }
                Effect::SetSelection(_) => {}
                Effect::Yank {
                    register,
                    text,
                    linewise,
                } => {
                    if register == '"' || register == '+' || register == '*' {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    }
                    let kind = if linewise { "lines" } else { "chars" };
                    self.status_message = Some(format!(
                        "Yanked {} {} to \"{}",
                        if linewise {
                            text.lines().count().max(1)
                        } else {
                            text.chars().count()
                        },
                        kind,
                        register
                    ));
                }
                Effect::PasteToPrompt(text) => {
                    let mode = self.session.term_mode();
                    let bytes = encode_paste(&text, mode);
                    self.session.scroll_to_bottom();
                    self.session.write_bytes(bytes);
                }
                Effect::OpenTarget(target) => {
                    let resolved = resolve_open_target(&target, self.current_cwd());
                    open_external_target(&resolved);
                    self.status_message = Some(format!("Opened: {target}"));
                }
                Effect::PaneCommand(cmd) => match cmd {
                    PaneCmd::FocusLeft => cx.emit(PaneAction::FocusDir(FocusDir::Left)),
                    PaneCmd::FocusRight => cx.emit(PaneAction::FocusDir(FocusDir::Right)),
                    PaneCmd::FocusUp => cx.emit(PaneAction::FocusDir(FocusDir::Up)),
                    PaneCmd::FocusDown => cx.emit(PaneAction::FocusDir(FocusDir::Down)),
                    PaneCmd::SplitHorizontal => cx.emit(PaneAction::Split {
                        pane: self.pane_id,
                        axis: SplitAxis::Horizontal,
                    }),
                    PaneCmd::SplitVertical => cx.emit(PaneAction::Split {
                        pane: self.pane_id,
                        axis: SplitAxis::Vertical,
                    }),
                    PaneCmd::Close => cx.emit(PaneAction::Close(self.pane_id)),
                    PaneCmd::Zoom => cx.emit(PaneAction::ToggleZoom),
                    PaneCmd::Equalize => cx.emit(PaneAction::Equalize),
                },
                Effect::ExCommand(cmd) => match cmd {
                    ExCmd::Split => cx.emit(PaneAction::Split {
                        pane: self.pane_id,
                        axis: SplitAxis::Horizontal,
                    }),
                    ExCmd::Vsplit => cx.emit(PaneAction::Split {
                        pane: self.pane_id,
                        axis: SplitAxis::Vertical,
                    }),
                    ExCmd::Quit => cx.emit(PaneAction::Close(self.pane_id)),
                    ExCmd::SetTheme(name) => cx.emit(PaneAction::SetTheme(name)),
                    ExCmd::Clear => {
                        self.session.write_bytes(vec![0x0c]);
                    }
                    ExCmd::NoHlSearch => {
                        self.row_cache.invalidate();
                    }
                    ExCmd::TabNew => cx.emit(PaneAction::TabNew),
                    ExCmd::TabNext => cx.emit(PaneAction::TabNext),
                    ExCmd::TabPrev => cx.emit(PaneAction::TabPrev),
                    ExCmd::TabClose => cx.emit(PaneAction::TabClose),
                    ExCmd::WriteFile(path) => self.write_scrollback_to_file(&path, cx),
                    ExCmd::SetOption { key, value } => {
                        self.apply_set_option(&key, value.as_deref(), cx);
                    }
                    ExCmd::SaveSession(name) => cx.emit(PaneAction::SaveSession(name)),
                    ExCmd::LoadSession(name) => cx.emit(PaneAction::LoadSession(name)),
                    ExCmd::ShellFilter { cmd, selection } => {
                        self.run_shell_filter(cmd, selection, cx);
                    }
                },
                Effect::SearchUpdate { query, backward } => {
                    let prefix = if backward { '?' } else { '/' };
                    self.status_message = Some(format!("{prefix}{query}"));
                }
                Effect::SearchNext { .. } => {}
                Effect::StatusMessage(msg) => {
                    self.status_message = Some(msg);
                }
                Effect::Bell => {
                    self.trigger_visual_bell(cx);
                }
            }
        }
    }
}

fn apply_config_keymaps(vim: &mut VimEngine, cfg: &Config) {
    let normal = KeymapTrie::from_string_map(&cfg.keys.normal).unwrap_or_default();
    let visual = KeymapTrie::from_string_map(&cfg.keys.visual).unwrap_or_default();
    vim.set_keymaps(normal, visual);
}

fn short_title(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Viminal".to_string();
    }
    if let Some(last) = trimmed.rsplit(['\\', '/']).next()
        && !last.is_empty()
    {
        return last.to_string();
    }
    trimmed.chars().take(24).collect()
}

fn resolve_open_target(target: &str, cwd: Option<PathBuf>) -> String {
    if target.starts_with("http://")
        || target.starts_with("https://")
        || target.starts_with("mailto:")
    {
        return target.to_string();
    }
    if target.starts_with("file://")
        && let Some(path) = term::parse_osc7_cwd(target)
    {
        return path.display().to_string();
    }
    // Strip trailing `:line` and `:line:col` digits without disturbing Windows drive letters (C:\...)
    let mut base = target;
    for _ in 0..2 {
        if let Some((prefix, digits)) = base.rsplit_once(':')
            && !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && !prefix.is_empty()
        {
            base = prefix;
        } else {
            break;
        }
    }
    let path = PathBuf::from(base);
    if path.is_absolute() {
        path.display().to_string()
    } else if let Some(dir) = cwd {
        dir.join(path).display().to_string()
    } else {
        base.to_string()
    }
}

fn open_external_target(target: &str) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", target])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(target).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() || self.scratchpad.is_some() {
            return;
        }
        if self.vim.mode() == Mode::Terminal && !self.leader_pending {
            self.session.scroll_to_bottom();
            self.session.write_bytes(text.as_bytes().to_vec());
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        _new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cur = self.snapshot.cursor?;
        let row = cur.viewport_row.unwrap_or(0);
        let x = f32::from(element_bounds.origin.x)
            + 4.0
            + (cur.col as f32) * f32::from(self.last_cell_w);
        let y = f32::from(element_bounds.origin.y) + (row as f32) * f32::from(self.last_cell_h);
        Some(Bounds::new(
            point(px(x), px(y)),
            size(self.last_cell_w, self.last_cell_h),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for TerminalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::from_palette(self.session.palette());
        let tui = self.snapshot.tui_active();
        let (mode_label, mode_color) = if let Some(ref buf) = self.scratchpad {
            if buf.mode() == Mode::Normal {
                ("BRIDGE", theme.accent)
            } else {
                ("INSERT", theme.green)
            }
        } else if self.vim.strict_passthrough() {
            ("PASSTHROUGH", theme.red)
        } else if self.leader_pending {
            ("LEADER", theme.amber)
        } else {
            match self.vim.mode() {
                Mode::Terminal if tui => ("TUI", theme.cyan),
                Mode::Terminal => match self.shell_vi_mode {
                    ShellViMode::Normal => ("NORMAL", theme.accent),
                    ShellViMode::Insert => ("INSERT", theme.green),
                    ShellViMode::Visual => ("VISUAL", theme.purple),
                    ShellViMode::Replace => ("REPLACE", theme.red),
                    ShellViMode::Unknown => ("TERM", theme.green),
                },
                Mode::Normal => ("SCROLL", theme.purple),
                Mode::Visual => ("VISUAL", theme.purple),
                Mode::VisualLine => ("V-LINE", theme.purple),
                Mode::VisualBlock => ("V-BLOCK", theme.purple),
                Mode::Search { backward } => {
                    if backward {
                        ("SEARCH ?", theme.amber)
                    } else {
                        ("SEARCH /", theme.amber)
                    }
                }
                Mode::CommandLine => ("CMD", theme.cyan),
                Mode::Hint => ("HINT", theme.amber),
            }
        };

        let showcmd = if self.leader_pending {
            "<C-Space>".to_string()
        } else if self.vim.mode() == Mode::Hint {
            format!("hint:{}", self.hint_input)
        } else {
            self.vim.showcmd().to_string()
        };
        let rec_tag = self.vim.recording_register().map(|r| format!("REC @{r}"));
        let scroll_tag = if self.vim.clamped_to_oldest() {
            "[oldest]".to_string()
        } else if self.snapshot.display_offset > 0 {
            format!("+{}L", self.snapshot.display_offset)
        } else {
            String::new()
        };
        let exit_tag = self.session.latest_exit_code().and_then(|code| {
            if code != 0 {
                Some(format!("exit {code}"))
            } else {
                None
            }
        });
        let dims = format!("{}×{}", self.snapshot.cols, self.snapshot.rows);

        let left_text = match self.vim.mode() {
            Mode::CommandLine => format!(":{}", self.vim.command_line().unwrap_or("")),
            Mode::Search { backward } => {
                let p = if backward { '?' } else { '/' };
                format!("{p}{}", self.vim.search_query().unwrap_or(""))
            }
            _ => self
                .status_message
                .clone()
                .unwrap_or_else(|| self.sidebar_subtitle()),
        };

        let scratchpad_panel = self.scratchpad.as_ref().map(|buf| {
            let (crow, ccol) = buf.cursor();
            let is_normal = buf.mode() == Mode::Normal;
            let rendered_lines: Vec<_> = buf
                .lines()
                .iter()
                .enumerate()
                .map(|(idx, line)| {
                    let display = if idx == crow {
                        let chars: Vec<char> = line.chars().collect();
                        let pos = ccol.min(chars.len());
                        let before: String = chars[..pos].iter().collect();
                        let marker = if is_normal { "█" } else { "▏" };
                        let after: String = if is_normal && pos < chars.len() {
                            chars[pos + 1..].iter().collect()
                        } else {
                            chars[pos..].iter().collect()
                        };
                        format!("{before}{marker}{after}")
                    } else {
                        line.clone()
                    };
                    div()
                        .flex()
                        .flex_row()
                        .gap_3()
                        .py(px(1.0))
                        .child(
                            div()
                                .w(px(20.0))
                                .text_color(theme.fg_dim)
                                .child(format!("{:>2}", idx + 1)),
                        )
                        .child(div().text_color(theme.fg).child(display))
                })
                .collect();

            let is_bridge = self.prompt_edit_req.is_some();
            let title = if is_bridge {
                "Edit prompt"
            } else {
                "Command scratchpad"
            };
            let pos_label = format!("Ln {}, Col {}", crow + 1, ccol + 1);
            let kbd = |label: &'static str| {
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(theme.surface_hover)
                    .border_1()
                    .border_color(theme.border_strong)
                    .text_color(theme.fg)
                    .child(label)
            };

            div()
                .flex_none()
                .mx_3()
                .mb_2()
                .rounded(px(10.0))
                .bg(theme.surface_elev)
                .border_1()
                .border_color(if is_bridge {
                    theme.border_strong
                } else {
                    theme.border
                })
                .overflow_hidden()
                .text_xs()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py(px(7.0))
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.fg)
                                .child(title),
                        )
                        .child(div().text_color(theme.fg_dim).child(pos_label)),
                )
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .bg(theme.surface_well)
                        .flex()
                        .flex_col()
                        .children(rendered_lines),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py(px(6.0))
                        .border_t_1()
                        .border_color(theme.border)
                        .text_color(theme.fg_muted)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(kbd("<CR>"))
                                .child("Replace")
                                .child(kbd("C-S-CR"))
                                .child("Run")
                                .child(kbd("Esc"))
                                .child("Cancel"),
                        )
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(if is_normal { theme.accent } else { theme.green })
                                .child(if is_normal { "NORMAL" } else { "INSERT" }),
                        ),
                )
                .with_animation(
                    "prompt-bridge-enter",
                    Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                    |el, delta| el.opacity(0.25 + 0.75 * delta).mt(px((1.0 - delta) * 8.0)),
                )
        });

        let wildmenu_bar = if self.vim.mode() == Mode::CommandLine
            && !self.vim.command_completions().is_empty()
        {
            let active = self.vim.command_completion_index();
            let items: Vec<_> = self
                .vim
                .command_completions()
                .iter()
                .enumerate()
                .take(12)
                .map(|(idx, cand)| {
                    let selected = active == Some(idx);
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(if selected {
                            theme.accent
                        } else {
                            theme.surface_elev
                        })
                        .text_color(if selected {
                            theme.on_accent
                        } else {
                            theme.fg_muted
                        })
                        .when(selected, |el| el.font_weight(gpui::FontWeight::SEMIBOLD))
                        .child(cand.clone())
                })
                .collect();
            Some(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py(px(5.0))
                    .bg(theme.surface_elev)
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .children(items),
                    )
                    .child(div().text_color(theme.fg_dim).child("Tab ⇥"))
                    .with_animation(
                        "wildmenu-enter",
                        Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                        |el, delta| el.opacity(0.2 + 0.8 * delta),
                    ),
            )
        } else {
            None
        };

        let sep = || div().w(px(1.0)).h(px(11.0)).bg(theme.border_strong);

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.surface)
            .track_focus(&self.focus_handle)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_scroll(cx.listener(Self::on_scroll_wheel))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .px_2()
                    .pt_2()
                    .when(self.visual_bell_active, |el| {
                        el.border_2().border_color(theme.amber)
                    })
                    .child(TerminalElement::new(cx.entity().clone())),
            )
            .when_some(scratchpad_panel, |el, panel| el.child(panel))
            .when_some(wildmenu_bar, |el, bar| el.child(bar))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(28.0))
                    .px_3()
                    .bg(theme.status_bg)
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.fg_muted)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(mode_color)
                                    .child(mode_label),
                            )
                            .child(sep())
                            .when_some(rec_tag, |el, tag| {
                                el.child(
                                    div()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.red)
                                        .child(tag),
                                )
                            })
                            .when(self.is_zoomed, |el| {
                                el.child(
                                    div()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.amber)
                                        .child("ZOOM"),
                                )
                            })
                            .child(
                                div()
                                    .text_color(
                                        if matches!(
                                            self.vim.mode(),
                                            Mode::CommandLine | Mode::Search { .. }
                                        ) {
                                            theme.fg
                                        } else {
                                            theme.fg_muted
                                        },
                                    )
                                    .child(left_text),
                            )
                            .when_some(exit_tag, |el, tag| {
                                el.child(div().text_color(theme.red).child(tag))
                            })
                            .when(!scroll_tag.is_empty(), |el| {
                                el.child(div().text_color(theme.cyan).child(scroll_tag))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .when(!showcmd.is_empty(), |el| {
                                el.child(div().text_color(theme.amber).child(showcmd))
                            })
                            .child(div().text_color(theme.fg_dim).child(if tui {
                                "tui"
                            } else {
                                "shell"
                            }))
                            .child(sep())
                            .child(div().text_color(theme.fg_dim).child(dims))
                            .when(self.options.audit_keys, |el| {
                                el.child(sep()).child(
                                    div()
                                        .text_color(theme.fg_dim)
                                        .child(format!("{:.2}ms", self.avg_frame_ms())),
                                )
                            }),
                    ),
            )
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        if let Some(req_id) = self.prompt_edit_req.take() {
            self.session
                .respond_prompt_edit(req_id, PromptEditResponse::Cancel);
        }
    }
}
