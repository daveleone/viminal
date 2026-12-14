//! Stateful, split-chunk-safe OSC 133 / OSC 7 / nonce-authenticated OSC 7777 scanner
//! and `SemanticZone` tracker.

use vim::{GridPos, LineId, SemanticZone};

use crate::prompt_bridge::{PromptEditRequest, base64_decode};

/// Vi editing mode reported by the active shell's line editor (PSReadLine / ZLE / Fish / Readline).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ShellViMode {
    #[default]
    Unknown,
    Normal,
    Insert,
    Visual,
    Replace,
}

impl ShellViMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "command" | "normal" | "vicmd" | "default" => Some(Self::Normal),
            "insert" | "main" | "viins" => Some(Self::Insert),
            "visual" | "visual_line" | "visual_block" => Some(Self::Visual),
            "replace" | "replace_one" => Some(Self::Replace),
            _ => None,
        }
    }
}

/// High-level semantic/integration OSC events extracted inline during VT parsing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OscEvent {
    PromptStart,
    InputStart,
    OutputStart,
    CommandEnd(Option<i32>),
    Cwd(String),
    ShellViMode(ShellViMode),
    ShellHello,
    PromptEditStart(PromptEditRequest),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanChunk<'a> {
    /// Raw bytes to feed into `vte::ansi::Processor::advance`.
    Bytes(&'a [u8]),
    /// Owned bytes buffered across an incomplete/untracked OSC sequence.
    Owned(Vec<u8>),
    /// Tracked OSC event occurring at the exact current cursor position.
    Osc(OscEvent),
    /// Observed `DECSET 2026` Synchronized Output toggle (`CSI ? 2026 h/l`).
    SyncOutput(bool),
    /// Observed `DECSET 2031` Color Scheme Reporting toggle (`CSI ? 2031 h/l`).
    ColorSchemeReporting(bool),
    /// Observed `CSI ? 996 n` Color Scheme DSR query.
    ColorSchemeQuery,
}

#[derive(Clone, Debug)]
enum State {
    Ground,
    SawEsc,
    InOsc { buf: Vec<u8>, saw_esc: bool },
    InCsi { buf: Vec<u8> },
}

const MAX_OSC_PAYLOAD: usize = 65_536;
const MAX_CSI_TRACKED: usize = 24;

/// Single-pass scanner that splits PTY byte streams only when tracked OSC sequences
/// (`133;`, `7;`, `7777;`) appear so `Term`'s cursor is exact when each marker fires.
pub struct OscScanner {
    nonce: String,
    state: State,
}

impl OscScanner {
    pub fn new(nonce: String) -> Self {
        Self {
            nonce,
            state: State::Ground,
        }
    }

    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// Feed an incoming byte slice, invoking `emit` in exact stream order.
    pub fn feed<'a>(&mut self, data: &'a [u8], mut emit: impl FnMut(ScanChunk<'a>)) {
        // Ultra-fast path: no ESC byte while in Ground state -> zero copy, zero allocation.
        if matches!(self.state, State::Ground) && !data.contains(&0x1b) {
            if !data.is_empty() {
                emit(ScanChunk::Bytes(data));
            }
            return;
        }

        let mut i = 0;
        let mut ground_start: Option<usize> = matches!(self.state, State::Ground).then_some(0);

        while i < data.len() {
            let b = data[i];
            match &mut self.state {
                State::Ground => {
                    if b == 0x1b {
                        if let Some(start) = ground_start.take()
                            && start < i
                        {
                            emit(ScanChunk::Bytes(&data[start..i]));
                        }
                        self.state = State::SawEsc;
                    }
                    i += 1;
                }
                State::SawEsc => {
                    if b == b']' {
                        self.state = State::InOsc {
                            buf: Vec::with_capacity(64),
                            saw_esc: false,
                        };
                        i += 1;
                    } else if b == b'[' {
                        self.state = State::InCsi {
                            buf: Vec::with_capacity(16),
                        };
                        i += 1;
                    } else {
                        // Not an OSC or CSI: emit the held ESC and resume Ground at current byte.
                        emit(ScanChunk::Owned(vec![0x1b]));
                        self.state = State::Ground;
                        ground_start = Some(i);
                    }
                }
                State::InCsi { buf } => {
                    // Only inspect private CSI sequences starting with `?` (2026/2031/996);
                    // flush any other CSI immediately so zero latency is added.
                    if buf.is_empty() && b != b'?' {
                        emit(ScanChunk::Owned(vec![0x1b, b'[', b]));
                        self.state = State::Ground;
                        ground_start = Some(i + 1);
                        i += 1;
                    } else if b.is_ascii_digit() || b == b'?' || b == b';' {
                        buf.push(b);
                        i += 1;
                        if buf.len() > MAX_CSI_TRACKED {
                            let mut raw = Vec::with_capacity(buf.len() + 2);
                            raw.extend_from_slice(b"\x1b[");
                            raw.extend_from_slice(buf);
                            emit(ScanChunk::Owned(raw));
                            self.state = State::Ground;
                            ground_start = Some(i);
                        }
                    } else {
                        // Final byte of the `?`-prefixed CSI: always forward raw bytes untouched,
                        // then emit any observed protocol sideband event.
                        buf.push(b);
                        let payload = std::mem::take(buf);
                        self.state = State::Ground;
                        ground_start = Some(i + 1);
                        i += 1;

                        let mut raw = Vec::with_capacity(payload.len() + 2);
                        raw.extend_from_slice(b"\x1b[");
                        raw.extend_from_slice(&payload);
                        emit(ScanChunk::Owned(raw));

                        match payload.as_slice() {
                            b"?2026h" => emit(ScanChunk::SyncOutput(true)),
                            b"?2026l" => emit(ScanChunk::SyncOutput(false)),
                            b"?2031h" => emit(ScanChunk::ColorSchemeReporting(true)),
                            b"?2031l" => emit(ScanChunk::ColorSchemeReporting(false)),
                            b"?996n" => emit(ScanChunk::ColorSchemeQuery),
                            _ => {}
                        }
                    }
                }
                State::InOsc { buf, saw_esc } => {
                    if *saw_esc {
                        if b == b'\\' {
                            // ST terminator (`ESC \`)
                            let payload = std::mem::take(buf);
                            self.state = State::Ground;
                            ground_start = Some(i + 1);
                            self.dispatch_osc(payload, true, &mut emit);
                            i += 1;
                        } else {
                            // Broken ESC inside OSC; flush raw bytes and restart at ESC
                            let mut raw = Vec::with_capacity(buf.len() + 3);
                            raw.extend_from_slice(b"\x1b]");
                            raw.extend_from_slice(buf);
                            raw.push(0x1b);
                            emit(ScanChunk::Owned(raw));
                            self.state = State::Ground;
                            ground_start = Some(i);
                        }
                    } else if b == 0x07 {
                        // BEL terminator
                        let payload = std::mem::take(buf);
                        self.state = State::Ground;
                        ground_start = Some(i + 1);
                        self.dispatch_osc(payload, false, &mut emit);
                        i += 1;
                    } else if b == 0x1b {
                        *saw_esc = true;
                        i += 1;
                    } else {
                        buf.push(b);
                        i += 1;
                        if buf.len() > MAX_OSC_PAYLOAD {
                            // Unbounded OSC (e.g., giant OSC 52): pass straight through to Term.
                            let mut raw = Vec::with_capacity(buf.len() + 2);
                            raw.extend_from_slice(b"\x1b]");
                            raw.extend_from_slice(buf);
                            emit(ScanChunk::Owned(raw));
                            self.state = State::Ground;
                            ground_start = Some(i);
                        }
                    }
                }
            }
        }

        if matches!(self.state, State::Ground)
            && let Some(start) = ground_start
            && start < data.len()
        {
            emit(ScanChunk::Bytes(&data[start..]));
        }
    }

    fn dispatch_osc<'a>(
        &self,
        payload: Vec<u8>,
        st_terminated: bool,
        emit: &mut impl FnMut(ScanChunk<'a>),
    ) {
        if let Some(ev) = self.parse_tracked_osc(&payload) {
            emit(ScanChunk::Osc(ev));
            return;
        }
        // Not a tracked OSC (or failed nonce check for 7777): forward non-7777 OSCs untouched to Term.
        if payload.starts_with(b"7777;") {
            // Silently drop unauthenticated private 7777 sequences.
            return;
        }
        let mut raw = Vec::with_capacity(payload.len() + 4);
        raw.extend_from_slice(b"\x1b]");
        raw.extend_from_slice(&payload);
        if st_terminated {
            raw.extend_from_slice(b"\x1b\\");
        } else {
            raw.push(0x07);
        }
        emit(ScanChunk::Owned(raw));
    }

    fn parse_tracked_osc(&self, payload: &[u8]) -> Option<OscEvent> {
        let s = std::str::from_utf8(payload).ok()?;
        let (code, rest) = s.split_once(';')?;
        match code {
            "133" => {
                let mut parts = rest.split(';');
                let tag = parts.next()?;
                match tag {
                    "A" => Some(OscEvent::PromptStart),
                    "B" => Some(OscEvent::InputStart),
                    "C" => Some(OscEvent::OutputStart),
                    "D" => {
                        let exit = parts.next().and_then(|p| p.parse::<i32>().ok());
                        Some(OscEvent::CommandEnd(exit))
                    }
                    _ => None,
                }
            }
            "7" => Some(OscEvent::Cwd(rest.to_string())),
            "7777" => {
                // Formats:
                //   7777;<nonce>;hello
                //   7777;<nonce>;vi-mode=<mode>
                //   7777;<nonce>;edit-start;req=<id>;cursor=<idx>;buf=<base64>
                let (nonce, body) = rest.split_once(';')?;
                if nonce != self.nonce {
                    return None;
                }
                if body == "hello" {
                    return Some(OscEvent::ShellHello);
                }
                if let Some(mode_str) = body.strip_prefix("vi-mode=") {
                    return ShellViMode::parse(mode_str).map(OscEvent::ShellViMode);
                }
                if let Some(args) = body.strip_prefix("edit-start;") {
                    let mut req_id = None;
                    let mut cursor = None;
                    let mut buf_b64 = None;
                    for kv in args.split(';') {
                        if let Some((k, v)) = kv.split_once('=') {
                            match k {
                                "req" => req_id = v.parse::<u64>().ok(),
                                "cursor" => cursor = v.parse::<usize>().ok(),
                                "buf" => buf_b64 = Some(v),
                                _ => {}
                            }
                        }
                    }
                    let raw = base64_decode(buf_b64?)?;
                    let buffer = String::from_utf8(raw).ok()?;
                    return Some(OscEvent::PromptEditStart(PromptEditRequest {
                        req_id: req_id?,
                        cursor: cursor?,
                        buffer,
                    }));
                }
                None
            }
            _ => None,
        }
    }
}

/// Tracks OSC 133 `SemanticZone`s per pane.
#[derive(Default, Debug)]
pub struct ZoneTracker {
    next_id: u64,
    zones: Vec<SemanticZone>,
    max_zones: usize,
}

impl ZoneTracker {
    pub fn new(max_zones: usize) -> Self {
        Self {
            next_id: 1,
            zones: Vec::new(),
            max_zones: max_zones.max(16),
        }
    }

    pub fn zones(&self) -> &[SemanticZone] {
        &self.zones
    }

    pub(crate) fn completed_marks(&self) -> impl DoubleEndedIterator<Item = (LineId, i32)> + '_ {
        self.zones
            .iter()
            .filter_map(|z| Some((z.prompt_start.line, z.end?.1)))
    }

    pub fn on_event(&mut self, ev: &OscEvent, cursor: GridPos) {
        match ev {
            OscEvent::PromptStart => {
                let id = self.next_id;
                self.next_id += 1;
                self.zones.push(SemanticZone {
                    id,
                    prompt_start: cursor,
                    input_start: None,
                    output_start: None,
                    end: None,
                });
                if self.zones.len() > self.max_zones {
                    let drop_n = self.zones.len() - self.max_zones;
                    self.zones.drain(0..drop_n);
                }
            }
            OscEvent::InputStart => {
                if let Some(last) = self.zones.last_mut()
                    && last.output_start.is_none()
                {
                    last.input_start = Some(cursor);
                } else {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.zones.push(SemanticZone {
                        id,
                        prompt_start: GridPos::new(cursor.line, 0),
                        input_start: Some(cursor),
                        output_start: None,
                        end: None,
                    });
                }
            }
            OscEvent::OutputStart => {
                if let Some(last) = self.zones.last_mut() {
                    last.output_start = Some(cursor.line);
                }
            }
            OscEvent::CommandEnd(code) => {
                if let Some(last) = self.zones.last_mut()
                    && last.end.is_none()
                {
                    last.end = Some((cursor.line, code.unwrap_or(0)));
                }
            }
            OscEvent::Cwd(_)
            | OscEvent::ShellViMode(_)
            | OscEvent::ShellHello
            | OscEvent::PromptEditStart(_) => {}
        }
    }

    pub fn prune_before(&mut self, oldest: LineId) {
        self.zones.retain(|z| {
            let latest = z
                .end
                .map(|(l, _)| l)
                .or(z.output_start)
                .or(z.input_start.map(|p| p.line))
                .unwrap_or(z.prompt_start.line);
            latest >= oldest
        });
    }
}

/// Decode the absolute path in an OSC 7 file URI, ignoring its host.
pub fn parse_osc7_cwd(uri: &str) -> Option<std::path::PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let mut bytes = path.bytes();
    let mut decoded = Vec::with_capacity(path.len());
    while let Some(b) = bytes.next() {
        decoded.push(if b == b'%' {
            let hi = char::from(bytes.next()?).to_digit(16)?;
            let lo = char::from(bytes.next()?).to_digit(16)?;
            (hi * 16 + lo) as u8
        } else {
            b
        });
    }
    if decoded.contains(&0) {
        return None;
    }
    let path = String::from_utf8(decoded).ok()?;
    let path = match path.as_bytes() {
        [b'/', drive, b':', b'/', ..] if drive.is_ascii_alphabetic() => &path[1..],
        _ => &path,
    };
    Some(path.into())
}

#[test]
fn cwd_paths() {
    for (uri, path) in [
        ("file://localhost/C:/Users/foo%20bar", "C:/Users/foo bar"),
        ("file://hostname/home/user/proj", "/home/user/proj"),
        ("file:///caf%C3%a9/%25+", "/caf\u{e9}/%+"),
        ("file:///", "/"),
    ] {
        assert_eq!(parse_osc7_cwd(uri), Some(path.into()));
    }
    for uri in [
        "https://host/foo",
        "file://host",
        "file:///%",
        "file:///%xx",
        "file:///%FF",
        "file:///%00",
    ] {
        assert_eq!(parse_osc7_cwd(uri), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_parses_osc_133_across_chunks() {
        let mut scanner = OscScanner::new("abc123".into());
        let mut out_bytes = Vec::new();
        let mut events = Vec::new();

        let chunks: &[&[u8]] = &[
            b"hello \x1b]13",
            b"3;A\x07PS C:\\>\x1b]133;B\x1b",
            b"\\echo hi\x1b]133;C\x07output\x1b]133;D;0\x07",
        ];

        for c in chunks {
            scanner.feed(c, |chunk| match chunk {
                ScanChunk::Bytes(b) => out_bytes.extend_from_slice(b),
                ScanChunk::Owned(b) => out_bytes.extend_from_slice(&b),
                ScanChunk::Osc(ev) => events.push(ev),
                _ => {}
            });
        }

        assert_eq!(
            String::from_utf8(out_bytes).unwrap(),
            "hello PS C:\\>echo hioutput"
        );
        assert_eq!(
            events,
            vec![
                OscEvent::PromptStart,
                OscEvent::InputStart,
                OscEvent::OutputStart,
                OscEvent::CommandEnd(Some(0)),
            ]
        );
    }

    #[test]
    fn authenticates_osc_7777_nonce() {
        let mut scanner = OscScanner::new("secret99".into());
        let mut events = Vec::new();
        let mut forwarded = Vec::new();

        let stream = b"\x1b]7777;wrong;vi-mode=Command\x07\x1b]7777;secret99;vi-mode=Command\x07\x1b]0;MyTitle\x07";
        scanner.feed(stream, |chunk| match chunk {
            ScanChunk::Bytes(b) => forwarded.extend_from_slice(b),
            ScanChunk::Owned(b) => forwarded.extend_from_slice(&b),
            ScanChunk::Osc(ev) => events.push(ev),
            _ => {}
        });

        assert_eq!(events, vec![OscEvent::ShellViMode(ShellViMode::Normal)]);
        // Untracked OSC 0 title passes through intact; spoofed 7777 was dropped
        assert_eq!(forwarded, b"\x1b]0;MyTitle\x07");
    }

    #[test]
    fn parses_hello_edit_start_and_private_csi_across_chunks() {
        use crate::prompt_bridge::base64_encode;

        let mut scanner = OscScanner::new("nonce42".into());
        let b64 = base64_encode("echo 界\nnext".as_bytes());
        let stream = format!(
            "\x1b]7777;nonce42;hello\x07\x1b[?2026hhi\x1b[?2026l\x1b[?2031h\x1b[?996n\x1b]7777;nonce42;edit-start;req=7;cursor=5;buf={b64}\x07"
        );
        let bytes = stream.as_bytes();
        let mut osc_events = Vec::new();
        let mut sync_events = Vec::new();
        let mut scheme_events = Vec::new();
        let mut queries = 0usize;
        let mut forwarded = Vec::new();

        // Feed 3 bytes at a time to stress split-chunk boundaries.
        for chunk in bytes.chunks(3) {
            scanner.feed(chunk, |ev| match ev {
                ScanChunk::Bytes(b) => forwarded.extend_from_slice(b),
                ScanChunk::Owned(b) => forwarded.extend_from_slice(&b),
                ScanChunk::Osc(o) => osc_events.push(o),
                ScanChunk::SyncOutput(v) => sync_events.push(v),
                ScanChunk::ColorSchemeReporting(v) => scheme_events.push(v),
                ScanChunk::ColorSchemeQuery => queries += 1,
            });
        }

        assert_eq!(sync_events, vec![true, false]);
        assert_eq!(scheme_events, vec![true]);
        assert_eq!(queries, 1);
        assert_eq!(forwarded, b"\x1b[?2026hhi\x1b[?2026l\x1b[?2031h\x1b[?996n");
        assert_eq!(
            osc_events,
            vec![
                OscEvent::ShellHello,
                OscEvent::PromptEditStart(PromptEditRequest {
                    req_id: 7,
                    cursor: 5,
                    buffer: "echo 界\nnext".into(),
                }),
            ]
        );
    }
}

#[test]
fn marks_follow_completed_prompts() {
    let mut tracker = ZoneTracker::new(16);
    for (line, code) in [(1, Some(0)), (4, Some(9)), (7, None)] {
        tracker.on_event(&OscEvent::PromptStart, GridPos::new(LineId(line), 0));
        if let Some(code) = code {
            tracker.on_event(
                &OscEvent::CommandEnd(Some(code)),
                GridPos::new(LineId(line + 2), 0),
            );
        }
    }
    assert_eq!(
        tracker.completed_marks().collect::<Vec<_>>(),
        [(LineId(1), 0), (LineId(4), 9)]
    );
    assert_eq!(tracker.completed_marks().next_back(), Some((LineId(4), 9)));
}
