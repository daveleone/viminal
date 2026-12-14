//! Cross-platform PTY session owning `alacritty_terminal::Term` + custom non-blocking I/O loop
//! with inline OSC 133 / OSC 7 / nonce-authenticated OSC 7777 extraction.

use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver as MpscReceiver, Sender as MpscSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event as AlacEvent, EventListener, OnResize, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::tty::{
    self, ChildEvent, EventedPty, EventedReadWrite, Options as PtyOptions,
};
use alacritty_terminal::vte::ansi;
use async_channel::{Receiver, Sender};
use parking_lot::Mutex;
use polling::{Event as PollingEvent, Events, PollMode, Poller};
use thiserror::Error;
use vim::SemanticZone;

use crate::color::Palette;
use crate::input::{InputKey, KeyEventKind, KeyModifiers, LogicalKey, encode_key};
use crate::osc::{OscEvent, OscScanner, ScanChunk, ShellViMode, ZoneTracker};
use crate::prompt_bridge::{PromptBridge, PromptEditRequest, PromptEditResponse};
use crate::shell::{generate_nonce, resolve_shell};
use crate::snapshot::{RenderSnapshot, TermTextSource, populate_snapshot_with_contrast};

const READ_BUFFER_SIZE: usize = 0x10_0000; // 1 MiB max buffer before forced lock
const MAX_LOCKED_READ: usize = u16::MAX as usize; // 64 KiB max parse slice per lock
/// Maximum time `DECSET 2026` Synchronized Output may hold UI wakeups before flushing.
const SYNC_OUTPUT_TIMEOUT: Duration = Duration::from_millis(16);

/// Global mutex serializing ConPTY creation on Windows to avoid pipe-stall races.
#[cfg(windows)]
static CONPTY_SPAWN_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Error)]
pub enum TermError {
    #[error("failed to spawn PTY: {0}")]
    PtySpawn(#[from] io::Error),
}

#[derive(Clone, Debug)]
pub struct SessionConfig {
    pub palette: Palette,
    pub min_contrast: f32,
    pub cols: usize,
    pub rows: usize,
    pub cell_width: u16,
    pub cell_height: u16,
    pub scrollback_lines: usize,
    pub shell_program: Option<String>,
    pub shell_args: Vec<String>,
    pub working_directory: Option<PathBuf>,
    pub shell_integration: bool,
    /// When true, automatically send `Esc` on initial prompt ready (OSC 133;B) so the shell starts in Normal mode.
    pub start_in_normal_mode: bool,
}

impl SessionConfig {
    pub fn from_config(cfg: &crate::Config) -> Self {
        Self {
            min_contrast: cfg.ui.min_contrast,
            palette: Palette::by_name(&cfg.theme).unwrap_or_default(),
            scrollback_lines: cfg.scrollback.lines,
            shell_program: cfg.shell.program.clone(),
            shell_args: cfg.shell.args.clone(),
            shell_integration: cfg.shell.integration,
            start_in_normal_mode: cfg.shell.start_in_normal_mode,
            ..Self::default()
        }
    }
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            palette: Palette::default(),
            min_contrast: 1.0,
            cols: 120,
            rows: 36,
            cell_width: 9,
            cell_height: 18,
            scrollback_lines: 10_000,
            shell_program: None,
            shell_args: Vec::new(),
            working_directory: None,
            shell_integration: true,
            start_in_normal_mode: true,
        }
    }
}

#[derive(Clone, Debug)]
pub enum TermEvent {
    Wakeup,
    Title(String),
    ResetTitle,
    Bell,
    ClipboardStore(String),
    CwdChanged(String),
    ShellViMode(ShellViMode),
    PromptReady,
    PromptEditRequest(PromptEditRequest),
    ChildExit(Option<ExitStatus>),
}

enum PtyMsg {
    Input(Vec<u8>),
    Resize(WindowSize),
    Shutdown,
}

#[derive(Clone)]
struct PtySender {
    tx: MpscSender<PtyMsg>,
    poller: Arc<Poller>,
}

impl PtySender {
    fn send(&self, msg: PtyMsg) {
        let _ = self.tx.send(msg);
        let _ = self.poller.notify();
    }
}

/// Coalescing `EventListener` forwarding events to the GPUI UI thread without flooding.
#[derive(Clone)]
pub struct SessionListener {
    dirty: Arc<AtomicBool>,
    sync_active: Arc<AtomicBool>,
    ui_tx: Sender<TermEvent>,
    pty_tx: Arc<Mutex<Option<PtySender>>>,
}

impl SessionListener {
    fn new(dirty: Arc<AtomicBool>, sync_active: Arc<AtomicBool>, ui_tx: Sender<TermEvent>) -> Self {
        Self {
            dirty,
            sync_active,
            ui_tx,
            pty_tx: Arc::new(Mutex::new(None)),
        }
    }

    fn attach_pty_sender(&self, sender: PtySender) {
        *self.pty_tx.lock() = Some(sender);
    }

    fn signal_wakeup(&self) {
        if self.sync_active.load(Ordering::Acquire) {
            return;
        }
        if !self.dirty.swap(true, Ordering::AcqRel) {
            let _ = self.ui_tx.try_send(TermEvent::Wakeup);
        }
    }
}

impl EventListener for SessionListener {
    fn send_event(&self, event: AlacEvent) {
        match event {
            AlacEvent::Wakeup => self.signal_wakeup(),
            AlacEvent::PtyWrite(text) => {
                if let Some(sender) = self.pty_tx.lock().as_ref() {
                    sender.send(PtyMsg::Input(text.into_bytes()));
                }
            }
            AlacEvent::Title(title) => {
                let _ = self.ui_tx.try_send(TermEvent::Title(title));
            }
            AlacEvent::ResetTitle => {
                let _ = self.ui_tx.try_send(TermEvent::ResetTitle);
            }
            AlacEvent::Bell => {
                let _ = self.ui_tx.try_send(TermEvent::Bell);
            }
            AlacEvent::ClipboardStore(_, text) => {
                let _ = self.ui_tx.try_send(TermEvent::ClipboardStore(text));
            }
            AlacEvent::ChildExit(status) => {
                let _ = self.ui_tx.try_send(TermEvent::ChildExit(Some(status)));
            }
            AlacEvent::Exit => {
                let _ = self.ui_tx.try_send(TermEvent::ChildExit(None));
            }
            AlacEvent::MouseCursorDirty
            | AlacEvent::ClipboardLoad(_, _)
            | AlacEvent::ColorRequest(_, _)
            | AlacEvent::TextAreaSizeRequest(_)
            | AlacEvent::CursorBlinkingChange => {}
        }
    }
}

struct TermSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Live terminal pane session managing `Term`, OSC 133 `SemanticZone`s, and PTY I/O thread.
pub struct TerminalSession {
    term: Arc<FairMutex<Term<SessionListener>>>,
    zones: Arc<Mutex<ZoneTracker>>,
    cwd: Arc<Mutex<Option<PathBuf>>>,
    shell_vi_mode: Arc<Mutex<ShellViMode>>,
    shell_integration_active: Arc<AtomicBool>,
    color_scheme_reporting: Arc<AtomicBool>,
    palette_is_light: Arc<AtomicBool>,
    prompt_bridge: Option<Arc<PromptBridge>>,
    pty_tx: PtySender,
    dirty: Arc<AtomicBool>,
    events_rx: Receiver<TermEvent>,
    palette: Palette,
    min_contrast: f32,
    _io_thread: Option<JoinHandle<()>>,
}

impl TerminalSession {
    pub fn spawn(config: SessionConfig) -> Result<Self, TermError> {
        let dirty = Arc::new(AtomicBool::new(false));
        let sync_active = Arc::new(AtomicBool::new(false));
        let (ui_tx, events_rx) = async_channel::bounded(256);
        let listener = SessionListener::new(dirty.clone(), sync_active.clone(), ui_tx.clone());

        let term_config = TermConfig {
            scrolling_history: config.scrollback_lines,
            ..TermConfig::default()
        };
        let size = TermSize {
            cols: config.cols.max(2),
            rows: config.rows.max(1),
        };
        let term = Arc::new(FairMutex::new(Term::new(
            term_config,
            &size,
            listener.clone(),
        )));
        let zones = Arc::new(Mutex::new(ZoneTracker::new(2048)));
        let cwd = Arc::new(Mutex::new(config.working_directory.clone()));
        let shell_vi_mode = Arc::new(Mutex::new(ShellViMode::Unknown));
        let shell_integration_active = Arc::new(AtomicBool::new(false));
        let color_scheme_reporting = Arc::new(AtomicBool::new(false));
        let palette_is_light = Arc::new(AtomicBool::new(config.palette.is_light()));

        let window_size = WindowSize {
            num_lines: size.rows as u16,
            num_cols: size.cols as u16,
            cell_width: config.cell_width.max(1),
            cell_height: config.cell_height.max(1),
        };

        let nonce = generate_nonce();
        let prompt_bridge = if config.shell_integration {
            PromptBridge::create(&nonce).ok().map(Arc::new)
        } else {
            None
        };
        let mut env = HashMap::new();
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());
        env.insert("TERM_PROGRAM".into(), "viminal".into());
        env.insert(
            "TERM_PROGRAM_VERSION".into(),
            env!("CARGO_PKG_VERSION").into(),
        );
        env.insert("VIMINAL".into(), "1".into());
        env.insert("VIMINAL_NONCE".into(), nonce.clone());
        if let Some(ref bridge) = prompt_bridge {
            env.insert("VIMINAL_IPC".into(), bridge.env_value().to_string());
        }

        #[cfg(target_os = "macos")]
        if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
            env.insert("LANG".into(), "en_US.UTF-8".into());
        }

        #[cfg(not(windows))]
        let integrated = if config.shell_integration && config.shell_args.is_empty() {
            let program = config
                .shell_program
                .clone()
                .or_else(|| std::env::var("SHELL").ok());
            program.zip(dirs::cache_dir()).and_then(|(program, cache)| {
                crate::shell::build_unix_shell_launch(&program, &cache.join("viminal/shell"))
            })
        } else {
            None
        };

        let shell = resolve_shell(
            config.shell_program,
            config.shell_args,
            config.shell_integration,
        );

        #[cfg(not(windows))]
        let shell = integrated
            .map(|(launch, vars)| {
                env.extend(vars);
                launch
            })
            .or(shell);

        let pty_options = PtyOptions {
            shell,
            working_directory: config.working_directory,
            drain_on_exit: true,
            env,
            #[cfg(target_os = "windows")]
            escape_args: false,
        };

        #[cfg(windows)]
        let pty = {
            let _guard = CONPTY_SPAWN_LOCK.lock();
            tty::new(&pty_options, window_size, 0)?
        };
        #[cfg(not(windows))]
        let pty = tty::new(&pty_options, window_size, 0)?;

        let poller = Arc::new(Poller::new()?);
        let (tx, rx) = mpsc::channel();
        let pty_tx = PtySender {
            tx,
            poller: poller.clone(),
        };
        listener.attach_pty_sender(pty_tx.clone());

        let io_thread = spawn_io_loop(
            pty,
            poller,
            rx,
            term.clone(),
            zones.clone(),
            cwd.clone(),
            shell_vi_mode.clone(),
            shell_integration_active.clone(),
            color_scheme_reporting.clone(),
            palette_is_light.clone(),
            sync_active,
            prompt_bridge.clone(),
            listener,
            ui_tx,
            nonce,
            config.start_in_normal_mode,
        );

        Ok(Self {
            term,
            zones,
            cwd,
            shell_vi_mode,
            shell_integration_active,
            color_scheme_reporting,
            palette_is_light,
            prompt_bridge,
            pty_tx,
            dirty,
            events_rx,
            palette: config.palette,
            min_contrast: config.min_contrast,
            _io_thread: Some(io_thread),
        })
    }

    pub fn current_cwd(&self) -> Option<PathBuf> {
        self.cwd.lock().clone()
    }

    pub fn events(&self) -> Receiver<TermEvent> {
        self.events_rx.clone()
    }

    pub fn write_bytes(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            self.pty_tx.send(PtyMsg::Input(bytes));
        }
    }

    pub fn resize(&self, cols: usize, rows: usize, cell_width: u16, cell_height: u16) {
        let cols = cols.max(2);
        let rows = rows.max(1);
        let size = TermSize { cols, rows };
        {
            let mut term = self.term.lock();
            term.resize(size);
        }
        self.pty_tx.send(PtyMsg::Resize(WindowSize {
            num_lines: rows as u16,
            num_cols: cols as u16,
            cell_width: cell_width.max(1),
            cell_height: cell_height.max(1),
        }));
    }

    pub fn scroll_display(&self, delta: isize) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Delta(delta as i32));
    }

    pub fn scroll_to_bottom(&self) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Bottom);
    }

    pub fn scroll_to_line_id(&self, target: vim::LineId) {
        let mut term = self.term.lock();
        let grid = term.grid();
        let history = grid.history_size() as i64;
        let rows = grid.screen_lines() as i64;
        let current_top = history - grid.display_offset() as i64;
        let target_i = target.0 as i64;
        if target_i < current_top {
            let delta = (current_top - target_i) as i32;
            term.scroll_display(Scroll::Delta(delta));
        } else if target_i >= current_top + rows {
            let delta = -((target_i - (current_top + rows - 1)) as i32);
            term.scroll_display(Scroll::Delta(delta));
        }
    }

    /// Position `target` as the top visible row of the viewport (used by `Effect::ScrollToLine`).
    pub fn scroll_top_to_line_id(&self, target: vim::LineId) {
        let mut term = self.term.lock();
        let grid = term.grid();
        let history = grid.history_size() as i64;
        let current_top = history - grid.display_offset() as i64;
        let delta = (current_top - target.0 as i64) as i32;
        if delta != 0 {
            term.scroll_display(Scroll::Delta(delta));
        }
    }

    pub fn term_mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    pub fn shell_vi_mode(&self) -> ShellViMode {
        *self.shell_vi_mode.lock()
    }

    pub fn zones(&self) -> Vec<SemanticZone> {
        self.zones.lock().zones().to_vec()
    }

    /// Clear coalesced dirty flag and copy visible grid into `out` under a brief fair lock.
    pub fn take_snapshot(&self, out: &mut RenderSnapshot) {
        self.dirty.store(false, Ordering::Release);
        let term = self.term.lock();
        populate_snapshot_with_contrast(&term, &self.palette, self.min_contrast, out);
    }

    /// Borrow a zero-copy `TextSource` for microsecond-scale `VimEngine` command evaluation.
    pub fn with_text_source<R>(
        &self,
        f: impl FnOnce(&TermTextSource<'_, SessionListener>) -> R,
    ) -> R {
        let term = self.term.lock();
        let zones = self.zones.lock();
        let src = TermTextSource::new(&term, zones.zones());
        f(&src)
    }

    pub fn set_min_contrast(&mut self, min_contrast: f32) {
        self.min_contrast = min_contrast;
    }

    pub fn set_palette(&mut self, palette: Palette) {
        let was_light = self
            .palette_is_light
            .swap(palette.is_light(), Ordering::AcqRel);
        self.palette = palette;
        if was_light != self.palette.is_light()
            && self.color_scheme_reporting.load(Ordering::Acquire)
        {
            self.write_bytes(color_scheme_reply(self.palette.is_light()));
        }
    }

    /// True once the child shell has emitted a nonce-authenticated `OSC 7777;...;hello`.
    pub fn shell_integration_active(&self) -> bool {
        self.shell_integration_active.load(Ordering::Acquire)
    }

    /// Request the active shell's live `$BUFFER` and `$CURSOR` via the Prompt-Editor Bridge.
    /// Returns `false` if shell integration is inactive (e.g. inside `ssh` or `cmd.exe`),
    /// ensuring we never inject stray escape sequences into unintegrated shells.
    pub fn trigger_prompt_edit(&self, win32_input_mode: bool) -> bool {
        if !self.shell_integration_active() || self.prompt_bridge.is_none() {
            return false;
        }
        #[cfg(windows)]
        {
            let mode = self.term_mode();
            let down = encode_key(
                &InputKey {
                    key: LogicalKey::F(12),
                    mods: KeyModifiers::CTRL | KeyModifiers::ALT,
                    text: None,
                    kind: KeyEventKind::Press,
                },
                mode,
                win32_input_mode,
            );
            self.write_bytes(down);
            if win32_input_mode {
                let up = encode_key(
                    &InputKey {
                        key: LogicalKey::F(12),
                        mods: KeyModifiers::CTRL | KeyModifiers::ALT,
                        text: None,
                        kind: KeyEventKind::Release,
                    },
                    mode,
                    true,
                );
                self.write_bytes(up);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = win32_input_mode;
            self.write_bytes(b"\x1b[7777;1~".to_vec());
        }
        true
    }

    /// Send the user's commit/execute/cancel decision back to the waiting shell widget.
    pub fn respond_prompt_edit(&self, req_id: u64, response: PromptEditResponse) {
        if let Some(ref bridge) = self.prompt_bridge {
            bridge.respond(req_id, response);
        }
    }

    pub fn latest_exit_code(&self) -> Option<i32> {
        self.zones
            .lock()
            .completed_marks()
            .next_back()
            .map(|(_, code)| code)
    }

    pub fn gutter_marks(&self) -> Vec<(vim::LineId, i32)> {
        self.zones.lock().completed_marks().collect()
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.pty_tx.send(PtyMsg::Shutdown);
    }
}

fn color_scheme_reply(is_light: bool) -> Vec<u8> {
    if is_light {
        b"\x1b[?997;2n".to_vec()
    } else {
        b"\x1b[?997;1n".to_vec()
    }
}

struct SyncState {
    deadline: Option<Instant>,
    suppressed_wakeup: bool,
}

#[allow(clippy::too_many_arguments)]
fn spawn_io_loop(
    mut pty: tty::Pty,
    poller: Arc<Poller>,
    rx: MpscReceiver<PtyMsg>,
    term: Arc<FairMutex<Term<SessionListener>>>,
    zones: Arc<Mutex<ZoneTracker>>,
    cwd: Arc<Mutex<Option<PathBuf>>>,
    shell_vi_mode: Arc<Mutex<ShellViMode>>,
    shell_integration_active: Arc<AtomicBool>,
    color_scheme_reporting: Arc<AtomicBool>,
    palette_is_light: Arc<AtomicBool>,
    sync_active: Arc<AtomicBool>,
    prompt_bridge: Option<Arc<PromptBridge>>,
    listener: SessionListener,
    ui_tx: Sender<TermEvent>,
    nonce: String,
    start_in_normal_mode: bool,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("viminal-pty-io".into())
        .spawn(move || {
            let mut parser: ansi::Processor = ansi::Processor::new();
            let mut scanner = OscScanner::new(nonce);
            let mut buf = vec![0u8; READ_BUFFER_SIZE];
            let mut write_queue: VecDeque<Vec<u8>> = VecDeque::new();
            let mut write_offset: usize = 0;
            let mut events = Events::with_capacity(NonZeroUsize::new(16).unwrap());
            let mut sent_initial_esc = false;
            let mut sync = SyncState {
                deadline: None,
                suppressed_wakeup: false,
            };

            let poll_opts = PollMode::Level;
            let mut interest = PollingEvent::readable(0);
            unsafe {
                let _ = pty.register(&poller, interest, poll_opts);
            }

            'outer: loop {
                // Drain messages from UI/Term
                while let Ok(msg) = rx.try_recv() {
                    match msg {
                        PtyMsg::Input(bytes) => write_queue.push_back(bytes),
                        PtyMsg::Resize(ws) => pty.on_resize(ws),
                        PtyMsg::Shutdown => break 'outer,
                    }
                }

                // Update poll interest based on pending writes
                let want_write = !write_queue.is_empty();
                if interest.writable != want_write {
                    interest.writable = want_write;
                    let _ = pty.reregister(&poller, interest, poll_opts);
                }

                let wait_timeout = sync
                    .deadline
                    .map(|dl| dl.saturating_duration_since(Instant::now()));

                events.clear();
                if let Err(err) = poller.wait(&mut events, wait_timeout) {
                    if err.kind() == ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }

                // Flush Synchronized Output hold if the 16 ms safety timeout elapsed.
                if let Some(dl) = sync.deadline
                    && Instant::now() >= dl
                {
                    sync.deadline = None;
                    sync_active.store(false, Ordering::Release);
                    if sync.suppressed_wakeup {
                        sync.suppressed_wakeup = false;
                        listener.signal_wakeup();
                    }
                }

                // Drain any newly queued messages woken via poller.notify()
                while let Ok(msg) = rx.try_recv() {
                    match msg {
                        PtyMsg::Input(bytes) => write_queue.push_back(bytes),
                        PtyMsg::Resize(ws) => pty.on_resize(ws),
                        PtyMsg::Shutdown => break 'outer,
                    }
                }

                // Check child exit
                if let Some(ChildEvent::Exited(status)) = pty.next_child_event() {
                    // Drain remaining bytes once before exiting
                    let _ = read_and_parse(
                        &mut pty,
                        &mut buf,
                        &term,
                        &zones,
                        &cwd,
                        &shell_vi_mode,
                        &shell_integration_active,
                        &color_scheme_reporting,
                        &palette_is_light,
                        &sync_active,
                        prompt_bridge.as_deref(),
                        &mut parser,
                        &mut scanner,
                        &listener,
                        &ui_tx,
                        &mut write_queue,
                        start_in_normal_mode,
                        &mut sent_initial_esc,
                        &mut sync,
                    );
                    let _ = ui_tx.try_send(TermEvent::ChildExit(status));
                    break 'outer;
                }

                // Perform non-blocking reads
                if events.iter().any(|e| e.readable)
                    && read_and_parse(
                        &mut pty,
                        &mut buf,
                        &term,
                        &zones,
                        &cwd,
                        &shell_vi_mode,
                        &shell_integration_active,
                        &color_scheme_reporting,
                        &palette_is_light,
                        &sync_active,
                        prompt_bridge.as_deref(),
                        &mut parser,
                        &mut scanner,
                        &listener,
                        &ui_tx,
                        &mut write_queue,
                        start_in_normal_mode,
                        &mut sent_initial_esc,
                        &mut sync,
                    )
                    .is_err()
                {
                    let _ = ui_tx.try_send(TermEvent::ChildExit(None));
                    break 'outer;
                }

                // Perform non-blocking writes
                while let Some(front) = write_queue.front() {
                    match pty.writer().write(&front[write_offset..]) {
                        Ok(0) => break,
                        Ok(n) => {
                            write_offset += n;
                            if write_offset >= front.len() {
                                write_queue.pop_front();
                                write_offset = 0;
                            }
                        }
                        Err(err)
                            if matches!(
                                err.kind(),
                                ErrorKind::WouldBlock | ErrorKind::Interrupted
                            ) =>
                        {
                            break;
                        }
                        Err(_) => break 'outer,
                    }
                }
            }

            let _ = pty.deregister(&poller);
        })
        .expect("failed to spawn PTY I/O thread")
}

#[allow(clippy::too_many_arguments)]
fn read_and_parse(
    pty: &mut tty::Pty,
    buf: &mut [u8],
    term: &Arc<FairMutex<Term<SessionListener>>>,
    zones: &Arc<Mutex<ZoneTracker>>,
    cwd: &Mutex<Option<PathBuf>>,
    shell_vi_mode: &Arc<Mutex<ShellViMode>>,
    shell_integration_active: &AtomicBool,
    color_scheme_reporting: &AtomicBool,
    palette_is_light: &AtomicBool,
    sync_active: &AtomicBool,
    prompt_bridge: Option<&PromptBridge>,
    parser: &mut ansi::Processor,
    scanner: &mut OscScanner,
    listener: &SessionListener,
    ui_tx: &Sender<TermEvent>,
    write_queue: &mut VecDeque<Vec<u8>>,
    start_in_normal_mode: bool,
    sent_initial_esc: &mut bool,
    sync: &mut SyncState,
) -> io::Result<()> {
    let mut unprocessed = 0;
    let mut processed = 0;
    let _lease = term.lease();
    let mut term_guard = None;

    loop {
        match pty.reader().read(&mut buf[unprocessed..]) {
            Ok(0) if unprocessed == 0 => break,
            Ok(got) => unprocessed += got,
            Err(err) => match err.kind() {
                ErrorKind::Interrupted | ErrorKind::WouldBlock => {
                    if unprocessed == 0 {
                        break;
                    }
                }
                _ => return Err(err),
            },
        }

        let guard = match &mut term_guard {
            Some(g) => g,
            None => term_guard.insert(match term.try_lock_unfair() {
                None if unprocessed >= READ_BUFFER_SIZE => term.lock_unfair(),
                None => continue,
                Some(g) => g,
            }),
        };

        scanner.feed(&buf[..unprocessed], |chunk| match chunk {
            ScanChunk::Bytes(slice) => parser.advance(&mut **guard, slice),
            ScanChunk::Owned(owned) => parser.advance(&mut **guard, &owned),
            ScanChunk::SyncOutput(active) => {
                sync_active.store(active, Ordering::Release);
                if active {
                    sync.deadline = Some(Instant::now() + SYNC_OUTPUT_TIMEOUT);
                } else {
                    sync.deadline = None;
                    if sync.suppressed_wakeup {
                        sync.suppressed_wakeup = false;
                        listener.signal_wakeup();
                    }
                }
            }
            ScanChunk::ColorSchemeReporting(enabled) => {
                color_scheme_reporting.store(enabled, Ordering::Release);
            }
            ScanChunk::ColorSchemeQuery => {
                write_queue.push_back(color_scheme_reply(palette_is_light.load(Ordering::Acquire)));
            }
            ScanChunk::Osc(ev) => {
                let grid = guard.grid();
                let history = grid.history_size() as i64;
                let pt = grid.cursor.point;
                let cursor = vim::GridPos::new(
                    vim::LineId((history + pt.line.0 as i64).max(0) as u64),
                    pt.column.0,
                );
                {
                    let mut zt = zones.lock();
                    zt.on_event(&ev, cursor);
                }
                match ev {
                    OscEvent::InputStart => {
                        let _ = ui_tx.try_send(TermEvent::PromptReady);
                        if start_in_normal_mode && !*sent_initial_esc {
                            *sent_initial_esc = true;
                            // Switch shell vi-mode into Normal (Command) mode immediately on startup
                            write_queue.push_back(vec![0x1b]);
                        }
                    }
                    OscEvent::Cwd(raw) => {
                        if let Some(path) = crate::parse_osc7_cwd(&raw) {
                            *cwd.lock() = Some(path);
                        }
                        let _ = ui_tx.try_send(TermEvent::CwdChanged(raw));
                    }
                    OscEvent::ShellViMode(mode) => {
                        shell_integration_active.store(true, Ordering::Release);
                        *shell_vi_mode.lock() = mode;
                        let _ = ui_tx.try_send(TermEvent::ShellViMode(mode));
                    }
                    OscEvent::ShellHello => {
                        shell_integration_active.store(true, Ordering::Release);
                    }
                    OscEvent::PromptEditStart(req) => {
                        shell_integration_active.store(true, Ordering::Release);
                        if let Some(bridge) = prompt_bridge {
                            bridge.note_pending(req.req_id);
                        }
                        let _ = ui_tx.try_send(TermEvent::PromptEditRequest(req));
                    }
                    OscEvent::PromptStart | OscEvent::OutputStart | OscEvent::CommandEnd(_) => {}
                }
            }
        });

        processed += unprocessed;
        unprocessed = 0;

        if processed >= MAX_LOCKED_READ {
            break;
        }
    }

    if processed > 0 {
        if sync.deadline.is_some() {
            sync.suppressed_wakeup = true;
        } else {
            listener.signal_wakeup();
        }
    }

    Ok(())
}
